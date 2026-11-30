use std::sync::Once;

static INIT: Once = Once::new();

pub fn setup_tracing_subscriber() {
    INIT.call_once(|| {
        tracing_subscriber::fmt()
            .with_env_filter(tracing_subscriber::EnvFilter::from_default_env())
            .with_test_writer() // output is captured per-test by the harness
            .init();
    });
}
