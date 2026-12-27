//! Opt-in smoke test for a machine with a local Docker engine, Buildx and
//! optionally a WSL distribution. No Docker mutations or global context changes.
#![cfg(windows)]
use container_viewer::docker;

mod support;

#[test]
#[ignore = "requires a live local Docker CLI and Engine with Buildx history"]
fn local_engine_and_wsl() {
    let contexts = docker::contexts().expect("context discovery");
    let original = docker::snapshot();
    let name = docker::context_name().unwrap();
    support::inventory();
    if let Ok(distro) = std::env::var("CV_TEST_WSL") {
        let wsl = format!("WSL: {distro}");
        assert!(contexts.iter().any(|(k, _)| k == &wsl));
        let selected = docker::switch_context(&wsl).expect("WSL engine");
        assert_eq!(selected.context, wsl);
        assert_eq!(original.run(docker::context_name).unwrap(), name);
        support::inventory();
    }
}
