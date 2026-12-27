//! Pick a renderer before Slint initializes its per-process backend.
use crate::AppWindow;
use anyhow::{Result, bail};
use slint::{ComponentHandle, GraphicsAPI, RenderingState};
use std::{
    env,
    ffi::{CStr, c_void},
    process::{self, Stdio},
    time::Duration,
};
use wait_timeout::ChildExt;

const PROBE: &str = "--probe-gpu";

pub fn select() -> Result<()> {
    if env::args_os().nth(1).is_some_and(|arg| arg == PROBE) {
        return probe();
    }
    let desktop = crate::desktop::provider();
    if env::var_os("SLINT_BACKEND").is_some_and(|value| !value.is_empty()) {
        // Let Slint read the user's override while keeping the host window style.
        desktop.window_backend().select()?;
        return Ok(());
    }

    let renderer = if gpu_available() {
        "femtovg"
    } else {
        "software"
    };
    desktop
        .window_backend()
        .backend_name("winit".into())
        .renderer_name(renderer.into())
        .select()?;
    Ok(())
}

// A render node can exist while the current display only supports llvmpipe.
// Probe the actual Slint context in isolation so a failed or hung GL driver
// cannot prevent startup or leave its libraries mapped in the software UI.
fn gpu_available() -> bool {
    let Ok(mut probe) = crate::desktop::provider().probe_command() else {
        return false;
    };
    let Ok(mut child) = probe
        .arg(PROBE)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
    else {
        return false;
    };
    match child.wait_timeout(Duration::from_secs(3)) {
        Ok(Some(status)) => status.success(),
        _ => {
            let _ = child.kill();
            let _ = child.wait();
            false
        }
    }
}

// Stop before presenting a frame or starting any Docker work.
fn probe() -> Result<()> {
    crate::desktop::provider()
        .probe_backend()
        .backend_name("winit-femtovg".into())
        .select()?;
    let ui = AppWindow::new()?;
    ui.window().set_rendering_notifier(|state, api| {
        if matches!(state, RenderingState::RenderingSetup) {
            let name = gl_renderer(api).unwrap_or_default();
            println!("{name}");
            process::exit(if accelerated(&name) { 0 } else { 1 });
        }
    })?;
    ui.run()?;
    bail!("No OpenGL context was created")
}

fn gl_renderer(api: &GraphicsAPI<'_>) -> Option<String> {
    let GraphicsAPI::NativeOpenGL { get_proc_address } = api else {
        return None;
    };
    let address = get_proc_address(c"glGetString");
    if address.is_null() {
        return None;
    }
    const GL_RENDERER: u32 = 0x1f01;
    type GetString = unsafe extern "system" fn(u32) -> *const u8;
    // SAFETY: Slint makes this GL context current during RenderingSetup.
    // glGetString has the above ABI and returns a context-owned, NUL-terminated
    // string or null. Copy it before leaving the callback.
    unsafe {
        let get_string = std::mem::transmute::<*const c_void, GetString>(address);
        let name = get_string(GL_RENDERER);
        (!name.is_null()).then(|| CStr::from_ptr(name.cast()).to_string_lossy().into_owned())
    }
}

fn accelerated(name: &str) -> bool {
    let name = name.trim().to_ascii_lowercase();
    !name.is_empty()
        && ![
            "llvmpipe",
            "softpipe",
            "swrast",
            "swiftshader",
            "lavapipe",
            "software",
            "basic render driver",
            "gdi generic",
        ]
        .iter()
        .any(|cpu| name.contains(cpu))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn software_gl_is_not_gpu_acceleration() {
        for name in [
            " ",
            "llvmpipe (LLVM 20.1.0, 256 bits)",
            "Mesa Softpipe",
            "swrast",
            "ANGLE (Google, Vulkan SwiftShader Device)",
            "zink (lavapipe)",
            "Software Rasterizer",
            "Apple Software Renderer",
            "Microsoft Basic Render Driver",
            "GDI Generic",
        ] {
            assert!(!accelerated(name), "{name}");
        }
    }

    #[test]
    fn hardware_renderers_can_also_use_mesa_and_llvm() {
        for name in [
            "Mesa Intel(R) UHD Graphics (CML GT2)",
            "AMD Radeon RX 6600 (radeonsi, navi23, LLVM 20.1.0)",
            "NVIDIA GeForce RTX 2070/PCIe/SSE2",
            "Apple M2 Pro",
            "Intel Iris Plus Graphics OpenGL Engine",
        ] {
            assert!(accelerated(name), "{name}");
        }
    }
}
