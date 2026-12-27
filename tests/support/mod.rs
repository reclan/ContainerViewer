//! Opt-in, read-only checks of the local Docker engine.
use container_viewer::docker;

pub fn inventory() {
    let info = docker::info().expect("engine");
    assert!(!info.version.is_empty());
    assert!(docker::local_endpoint(&info.endpoint));
    let containers = docker::containers().expect("containers");
    docker::stats().expect("stats");
    if let Some(first) = containers.iter().find(|c| !c.logging_disabled()) {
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
