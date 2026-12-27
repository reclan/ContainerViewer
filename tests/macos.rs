//! Run explicitly on a Mac with a local engine and Buildx history.
#![cfg(target_os = "macos")]

use container_viewer::docker;
mod support;

#[test]
#[ignore = "requires a running Docker VM with Buildx history"]
fn local_docker_vm() {
    let before = docker::context_name().expect("active context");
    docker::contexts().expect("context discovery");
    support::inventory();
    assert_eq!(docker::context_name().unwrap(), before);
}
