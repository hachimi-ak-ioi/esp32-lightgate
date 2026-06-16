mod calibration;
mod damping;
mod experiment;
mod explosion;
mod inelastic;
mod momentum;
mod mqtt;
mod pendulum;
mod storage;
mod web;

#[tokio::main]
async fn main() {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| "lightgate_host=info".into()),
        )
        .init();

    let broker_host = std::env::var("MQTT_BROKER").unwrap_or_else(|_| "192.168.137.1".into());
    let broker_port: u16 = std::env::var("MQTT_PORT")
        .unwrap_or_else(|_| "1883".into())
        .parse()
        .unwrap_or(1883);
    let listen_addr = std::env::var("LISTEN_ADDR").unwrap_or_else(|_| "0.0.0.0:8080".into());

    tracing::info!("LightGate Host starting...");
    tracing::info!("MQTT broker: {broker_host}:{broker_port}");
    tracing::info!("Web panel: http://{listen_addr}");

    let (event_tx, cmd_tx) = mqtt::start(&broker_host, broker_port).await;

    let app = web::router(event_tx, cmd_tx);

    let listener = tokio::net::TcpListener::bind(&listen_addr)
        .await
        .expect("failed to bind LISTEN_ADDR address");
    tracing::info!("listening on {listen_addr}");

    axum::serve(listener, app)
        .await
        .expect("axum serve failed");
}
