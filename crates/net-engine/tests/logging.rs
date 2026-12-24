use std::fs;

#[test]
fn engine_log_summarizes_repeated_failures_and_redacts_credentials() {
    let dir = std::env::temp_dir().join(format!("engine-tracing-{}", std::process::id()));
    let _handle = net_engine::logging::init(&dir, None).unwrap();
    for skipped in 0..1000 {
        tracing::warn!(skipped, "event stream lagged");
    }
    tracing::error!("stop failed");
    tracing::info!("p2pjoin1:FAKE_INVITE");
    tracing::info!("p2pack1:FAKE_REPLY");
    tracing::info!("recovery_token=FAKE_BACKUP");
    let path = fs::read_dir(&dir).unwrap().next().unwrap().unwrap().path();
    let text = fs::read_to_string(path).unwrap();
    assert!(!text.contains("FAKE_"));
    assert!(text.contains("stop failed"));
    assert!(text.contains("suppressed=10"));
    assert_eq!(text.matches("event stream lagged").count(), 2);
    fs::remove_dir_all(dir).ok();
}
