//! Publishes ledger events to the RabbitMQ fanout exchange.

use anyhow::Result;
use deadpool_lapin::{Config, Pool, PoolConfig, Runtime};
use lapin::options::ExchangeDeclareOptions;
use lapin::types::FieldTable;
use lapin::{BasicProperties, ConnectionProperties, ExchangeKind};
use serde::Serialize;
use tracing::{error, info, warn};

use crate::metrics;

/// Exchange name for ledger transaction events.
pub const LEDGER_EXCHANGE: &str = "finance.ledger.transactions";

/// Event payload for a recorded transaction.
#[derive(Debug, Clone, Serialize)]
pub struct TransactionRecordedEvent {
    /// Unique transaction ID.
    pub transaction_id: String,
    /// Human-readable description.
    pub description: String,
    /// Calendar date (ISO `YYYY-MM-DD`).
    pub date: String,
    /// Recorded timestamp (ISO 8601).
    pub recorded_at: String,
    /// The transaction entries.
    pub entries: Vec<EventEntry>,
}

/// A single event entry.
#[derive(Debug, Clone, Serialize)]
pub struct EventEntry {
    /// Account ID.
    pub account_id: String,
    /// Account name.
    pub account_name: Option<String>,
    /// Debit amount.
    pub debit_amount: String,
    /// Credit amount.
    pub credit_amount: String,
}

/// RabbitMQ pool for publishing events.
///
/// An `EventPublisher` created with [`Self::disabled`] owns no pool and skips
/// all broker work, so the optional broker dependency can be turned off with a
/// single flag (`EVENTS_ENABLED=false`).
#[derive(Clone)]
pub struct EventPublisher {
    pool: Option<Pool>,
}

/// Declares the ledger exchange on the given pool, returning an error suitable for logging.
async fn declare_exchange(pool: &Pool) -> Result<()> {
    let conn = pool.get().await?;
    let channel = conn.create_channel().await?;
    channel
        .exchange_declare(
            LEDGER_EXCHANGE.into(),
            ExchangeKind::Fanout,
            ExchangeDeclareOptions {
                durable: true,
                ..Default::default()
            },
            FieldTable::default(),
        )
        .await?;
    Ok(())
}

impl EventPublisher {
    /// Creates a publisher backed by RabbitMQ at `rabbitmq_url`.
    ///
    /// Panics if the pool cannot be created (the URL is malformed). The exchange
    /// is declared in a background task that retries with capped backoff until
    /// the broker is reachable.
    pub fn new(rabbitmq_url: &str) -> Self {
        // Build the pool via `deadpool_lapin::Config`; this is the supported way
        // to select the async runtime in deadpool-lapin 0.14+ (the runtime is
        // baked into the `Manager` at construction time).
        let config = Config {
            url: Some(rabbitmq_url.to_string()),
            pool: Some(PoolConfig {
                max_size: 5,
                ..Default::default()
            }),
        };

        let pool = config
            .create_pool(ConnectionProperties::default, Runtime::Tokio1)
            .expect("Failed to create RabbitMQ pool");

        let publisher = Self { pool: Some(pool) };

        // Best-effort async setup. Declare the exchange and spawn a task to
        // retry until connected (RabbitMQ may not be up yet at backend start).
        let Some(pool_clone) = publisher.pool.clone() else {
            return publisher;
        };
        tokio::spawn(async move {
            let mut delay = std::time::Duration::from_secs(5);
            loop {
                match declare_exchange(&pool_clone).await {
                    Ok(()) => {
                        info!("RabbitMQ exchange '{}' declared", LEDGER_EXCHANGE);
                        break;
                    }
                    Err(error) => {
                        warn!(
                            "RabbitMQ setup failed, retrying in {}s: {}",
                            delay.as_secs(),
                            error
                        );
                    }
                }
                tokio::time::sleep(delay).await;
                delay = (delay * 2).min(std::time::Duration::from_secs(60));
            }
        });

        publisher
    }

    /// Creates a publisher that never connects to RabbitMQ.
    pub fn disabled() -> Self {
        Self { pool: None }
    }

    /// Returns whether event publishing is enabled.
    pub fn is_enabled(&self) -> bool {
        self.pool.is_some()
    }

    /// Publishes a `TransactionRecorded` event to the fanout exchange.
    ///
    /// Returns `Ok(())` on success. If RabbitMQ is unavailable or publishing is
    /// disabled, logs a warning and returns `Ok(())`. Events are recoverable
    /// from the DB `events` table, so the ledger itself is never blocked on the
    /// broker.
    pub async fn publish_transaction_recorded(
        &self,
        event: &TransactionRecordedEvent,
    ) -> Result<()> {
        let Some(pool) = &self.pool else {
            return Ok(());
        };
        let body = serde_json::to_vec(event)?;

        match pool.get().await {
            Ok(conn) => {
                let channel_result = conn.create_channel().await;
                match channel_result {
                    Ok(channel) => {
                        let publish_result = channel
                            .basic_publish(
                                LEDGER_EXCHANGE.into(),
                                "".into(),
                                Default::default(),
                                body.as_slice(),
                                BasicProperties::default()
                                    .with_content_type("application/json".into())
                                    .with_delivery_mode(2), // persistent
                            )
                            .await;
                        match publish_result {
                            Ok(_) => {
                                metrics::set_rabbitmq_connected(true);
                                info!(
                                    "Published TransactionRecorded event for tx {}",
                                    event.transaction_id
                                );
                                Ok(())
                            }
                            Err(e) => {
                                metrics::inc_ledger_event_publish_failures();
                                metrics::set_rabbitmq_connected(false);
                                error!("Failed to publish event to RabbitMQ: {}", e);
                                Ok(()) // recoverable — events are stored in DB
                            }
                        }
                    }
                    Err(e) => {
                        metrics::set_rabbitmq_connected(false);
                        warn!("Failed to create channel, skipping publish: {}", e);
                        Ok(())
                    }
                }
            }
            Err(e) => {
                metrics::set_rabbitmq_connected(false);
                warn!("RabbitMQ connection unavailable, skipping publish: {}", e);
                Ok(())
            }
        }
    }

    /// Convenience for constructing a `TransactionRecordedEvent` from ledger data.
    #[allow(clippy::too_many_arguments)]
    pub fn make_transaction_recorded_event(
        transaction_id: &uuid::Uuid,
        description: &str,
        date: &chrono::NaiveDate,
        entries: &[crate::models::LedgerEntry],
    ) -> TransactionRecordedEvent {
        TransactionRecordedEvent {
            transaction_id: transaction_id.to_string(),
            description: description.to_string(),
            date: date.to_string(),
            recorded_at: entries
                .first()
                .map(|e| e.recorded_at.to_rfc3339())
                .unwrap_or_else(|| chrono::Utc::now().to_rfc3339()),
            entries: entries
                .iter()
                .map(|e| EventEntry {
                    account_id: e.account_id.to_string(),
                    account_name: e.account_name.clone(),
                    debit_amount: e.debit_amount.to_string(),
                    credit_amount: e.credit_amount.to_string(),
                })
                .collect(),
        }
    }

    /// Returns whether RabbitMQ is currently reachable (used by health check).
    ///
    /// Returns `false` when publishing is disabled; callers should check
    /// [`Self::is_enabled`] first to distinguish "disabled" from "unreachable".
    pub async fn is_healthy(&self) -> bool {
        let Some(pool) = &self.pool else {
            return false;
        };
        match pool.get().await {
            Ok(conn) => conn.create_channel().await.is_ok(),
            Err(_) => false,
        }
    }
}
