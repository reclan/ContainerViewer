# ContainerViewer changes to winit

The upstream source is [winit 0.30.13](https://crates.io/crates/winit/0.30.13) under Apache-2.0. The SHA-256 of its published crate is `a6755fa58a9f8350bd1e472d4c3fcc25f824ec358933bba33306d0b63df5978d`.

ContainerViewer modifies the Linux X11 backend in `src/platform_impl/linux/x11/`. The connection checks the negotiated XInput version. If the server cannot support the full XI2 event mask, the event loop and windows select core events, process mouse and focus transitions, and use the core pointer query. This allows X2Go sessions running nxagent with XInput 1.3 to use the same desktop UI.

The changes are confined to `xdisplay.rs`, `mod.rs`, `window.rs`, `event_processor.rs` and `util/input.rs`. Recheck the fallback on nxagent and a modern X server when upgrading winit. A valid legacy session must accept clicks, wheel events, focus changes and keyboard input.
