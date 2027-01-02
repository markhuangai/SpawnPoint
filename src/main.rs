fn main() {
    let start = std::time::Instant::now();
    if let Err(error) = spawnpoint::start() {
        let code = match error.to_string().as_str() {
            "config_read" => "config_read",
            "config_invalid" => "config_invalid",
            "worker_disconnected" => {
                eprintln!("stage=runtime code=worker_disconnected");
                std::process::exit(1);
            }
            "worker_permissions" => std::process::exit(1),
            "state_unavailable" => "state_unavailable",
            _ => "startup_failed",
        };
        eprintln!(
            "stage=startup build={} run={} elapsed_ms={} code={code}",
            env!("CARGO_PKG_VERSION"),
            std::process::id(),
            start.elapsed().as_millis()
        );
        std::process::exit(1);
    }
}
