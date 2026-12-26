//! SMTP delivery shared by the analytics reports and the alerts.

use lettre::{
    address::AddressError,
    message::{header, Mailbox, Message, MultiPart, SinglePart},
    transport::smtp::{
        authentication::Credentials,
        client::{Tls, TlsParameters},
    },
    AsyncSmtpTransport, AsyncTransport, Tokio1Executor,
};
use std::{fmt::Display, time::Duration};
use tracing::{debug, error, info};

use crate::{
    config::models::SmtpConfig,
    error::{AppError, Result},
};

/// Sends HTML email through the configured SMTP server.
///
/// Build one per run and reuse it: the transport keeps a connection pool.
#[derive(Clone)]
pub struct Mailer {
    transport: AsyncSmtpTransport<Tokio1Executor>,
    from: Mailbox,
    dry_run: bool,
}

impl Mailer {
    /// With `dry_run`, every send is only logged.
    pub fn new(config: &SmtpConfig, dry_run: bool) -> Result<Self> {
        let credentials = Credentials::new(config.username.clone(), config.password.clone());

        let tls = if config.tls {
            let parameters = if config.skip_tls_verify {
                TlsParameters::builder(config.host.clone())
                    .dangerous_accept_invalid_certs(true)
                    .build()?
            } else {
                TlsParameters::new(config.host.clone())?
            };
            Tls::Required(parameters)
        } else {
            Tls::None
        };

        let transport = AsyncSmtpTransport::<Tokio1Executor>::relay(&config.host)?
            .credentials(credentials)
            .port(config.port)
            .tls(tls)
            .timeout(Some(Duration::from_secs(config.timeout_seconds)))
            .build();

        Ok(Self {
            transport,
            from: config.from.parse()?,
            dry_run,
        })
    }

    /// Sends `html` to each recipient as its own message, so recipients
    /// never see each other's addresses. Every recipient is tried; if any
    /// fail, the one error names each of them.
    pub async fn send_html(&self, recipients: &[String], subject: &str, html: &str) -> Result<()> {
        debug!("Sending email to {} recipients", recipients.len());

        let mut failures = Vec::new();
        for recipient in recipients {
            if let Err(e) = self.send_html_to(recipient, subject, html).await {
                error!("Recipient {recipient}: {e}");
                failures.push(format!("{recipient}: {e}"));
            }
        }

        if failures.is_empty() {
            Ok(())
        } else {
            Err(AppError::Delivery(format!(
                "Failed to send to {} of {} recipients: {}",
                failures.len(),
                recipients.len(),
                failures.join("; ")
            )))
        }
    }

    /// Sends `html` to one recipient, or only logs it in a dry run. The error
    /// does not name the recipient: the caller adds that, once, along with
    /// whatever else it reports about them.
    pub async fn send_html_to(&self, recipient: &str, subject: &str, html: &str) -> Result<()> {
        if self.dry_run {
            info!("Dry run, not sending to {}: {}", recipient, subject);
            return Ok(());
        }

        let failed = |e: &dyn Display| AppError::Smtp(format!("Failed to send email: {e}"));

        let to: Mailbox = recipient.parse().map_err(|e: AddressError| failed(&e))?;
        let email = Message::builder()
            .from(self.from.clone())
            .to(to)
            .subject(subject)
            .multipart(
                MultiPart::alternative().singlepart(
                    SinglePart::builder()
                        .header(header::ContentType::TEXT_HTML)
                        .body(html.to_string()),
                ),
            )
            .map_err(|e| failed(&e))?;

        self.transport.send(email).await.map_err(|e| failed(&e))?;
        info!("Sent to {}: {}", recipient, subject);
        Ok(())
    }
}
