mod solarman;

use axum::{
    Router,
    extract::State,
    http::{StatusCode, header},
    response::IntoResponse,
    routing::get,
};
use clap::Parser;
use solarman::{LoggerConfig, poll_logger};
use std::{net::SocketAddr, time::Duration};
use tokio::{net::TcpListener, sync::watch, time};

/// Prometheus exporter for Solarman loggers.
#[derive(Parser, Debug)]
#[command(version, about)]
struct Args {
    /// Address and port to bind the HTTP metrics server to.
    #[arg(long, env = "HELIOS_LISTEN_ADDR", default_value = "0.0.0.0:9105")]
    listen_addr: SocketAddr,

    /// Interval in seconds between Solarman logger polls.
    #[arg(
        long,
        env = "HELIOS_POLL_INTERVAL_SECS",
        default_value_t = 10,
        value_parser = clap::value_parser!(u64).range(1..)
    )]
    poll_interval_secs: u64,

    /// Hostname or IP address of the Solarman V5 logger.
    #[arg(long, env = "HELIOS_LOGGER_HOST")]
    logger_host: String,

    /// TCP port of the Solarman V5 logger.
    #[arg(long, env = "HELIOS_LOGGER_PORT", default_value_t = 8899)]
    logger_port: u16,

    /// Serial number of the Solarman V5 logger (auto-detected if omitted).
    #[arg(long, env = "HELIOS_LOGGER_SERIAL")]
    logger_serial: Option<u32>,

    /// Modbus RTU slave ID of the inverter behind the logger.
    #[arg(long, env = "HELIOS_MODBUS_SLAVE_ID", default_value_t = 1)]
    modbus_slave_id: u8,

    /// Timeout in seconds for Solarman TCP connect and packet I/O.
    #[arg(
        long,
        env = "HELIOS_LOGGER_TIMEOUT_SECS",
        default_value_t = 5,
        value_parser = clap::value_parser!(u64).range(1..)
    )]
    logger_timeout_secs: u64,
}

#[derive(Clone, Default)]
struct MetricsSnapshot {
    body: String,
    healthy: bool,
}

#[tokio::main(flavor = "current_thread")]
async fn main() {
    let args = Args::parse();
    let logger_config = LoggerConfig {
        host: args.logger_host,
        port: args.logger_port,
        serial: args.logger_serial,
        slave_id: args.modbus_slave_id,
        timeout: Duration::from_secs(args.logger_timeout_secs),
    };
    let (tx, rx) = watch::channel(MetricsSnapshot::default());

    let poller_handle = tokio::spawn(poll_loop(
        tx,
        Duration::from_secs(args.poll_interval_secs),
        logger_config,
    ));

    let app = Router::new()
        .route("/metrics", get(metrics_handler))
        .with_state(rx);

    let listener = TcpListener::bind(args.listen_addr)
        .await
        .unwrap_or_else(|e| panic!("failed to bind {}: {e}", args.listen_addr));

    axum::serve(listener, app)
        .with_graceful_shutdown(shutdown_signal())
        .await
        .expect("HTTP server error");

    poller_handle.abort();
}

async fn poll_loop(
    tx: watch::Sender<MetricsSnapshot>,
    poll_interval: Duration,
    config: LoggerConfig,
) {
    let mut interval = time::interval(poll_interval);
    // Prevent burst catch-up queries on the RS-485 bus if a poll cycle stalls
    interval.set_missed_tick_behavior(time::MissedTickBehavior::Delay);
    let mut cached_serial = config.serial;

    loop {
        interval.tick().await;

        let snapshot = match poll_logger(&config, &mut cached_serial).await {
            Ok(metrics) => MetricsSnapshot {
                body: metrics.render_prometheus(),
                healthy: true,
            },
            Err(err) => {
                eprintln!("failed to poll Solarman logger: {err}");
                MetricsSnapshot {
                    body: "# HELP solarman_up Whether the last Solarman logger poll succeeded.\n# TYPE solarman_up gauge\nsolarman_up 0\n".to_string(),
                    healthy: false,
                }
            }
        };

        let _ = tx.send(snapshot);
    }
}

async fn metrics_handler(State(rx): State<watch::Receiver<MetricsSnapshot>>) -> impl IntoResponse {
    let snapshot = rx.borrow().clone();
    let status = if snapshot.healthy {
        StatusCode::OK
    } else {
        StatusCode::SERVICE_UNAVAILABLE
    };

    (
        status,
        [(
            header::CONTENT_TYPE,
            "text/plain; version=0.0.4; charset=utf-8",
        )],
        snapshot.body,
    )
}

async fn shutdown_signal() {
    let _ = tokio::signal::ctrl_c().await;
}
