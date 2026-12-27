//! Opt-in smoke test for a machine with a local Docker engine, Buildx and
//! optionally a WSL distribution. No Docker mutations or global context changes.
#![cfg(windows)]
use container_viewer::docker;

fn inventory() {
    let info = docker::info().expect("engine");
    assert!(!info.version.is_empty());
    assert!(docker::local_endpoint(&info.endpoint));
    let containers = docker::containers().expect("containers");
    docker::stats().expect("stats");
    if let Some(first) = containers.first() {
        docker::logs(&first.id, 10, "").expect("logs");
    }
    docker::images().expect("images");
    docker::volumes().expect("volumes");
    let builds = docker::builds().expect("builds");
    if let Some(build) = builds.iter().find(|b| b.status == "completed") {
        docker::build_details::inspect_meta(&build.ref_id, || false).expect("build metadata");
    }
    docker::disk().expect("disk usage");
}

#[test]
#[ignore = "requires a live local Docker CLI and Engine with Buildx history"]
fn local_engine_and_wsl() {
    let contexts = docker::contexts().expect("context discovery");
    let original = docker::snapshot();
    let name = docker::context_name().unwrap();
    inventory();
    if let Ok(distro) = std::env::var("CV_TEST_WSL") {
        let wsl = format!("WSL: {distro}");
        assert!(contexts.iter().any(|(k, _)| k == &wsl));
        let selected = docker::switch_context(&wsl).expect("WSL engine");
        assert_eq!(selected.context, wsl);
        assert_eq!(original.run(docker::context_name).unwrap(), name);
        inventory();
    }
}
