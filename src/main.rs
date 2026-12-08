//! Kinetic PDF entry point: isolated helper dispatch before native GUI startup.
//!
//! PATH: src/main.rs
//! CONSUMED BY: Windows desktop/Store launch and owned rendering/signing children.
//! Signing stdin is handled before PDFium, updater, window or key initialization.

// No console window behind the app in release builds.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use eframe::egui;
use kinetic_pdf::app;

// On a laptop with integrated and discrete graphics, NVIDIA's and AMD's
// drivers give an exe exporting these the discrete GPU, where otherwise Windows
// picks the integrated one. Drawing a heavy sheet, and zooming and panning it,
// is many times faster there -- a zoom step on a dense sheet took 38 ms on the
// discrete GPU and about 1,300 ms on the integrated one -- and speed is what
// this app is for. build.rs exports them.
//
// v0.9.3 dropped them because on a hybrid laptop pages could jump backwards
// while scrolling (docs/jitter-investigation.md). That was OpenGL's vsync
// handing frames across to the integrated GPU out of order, not the discrete
// GPU as such; frames are now paced by the app instead (app/pacing.rs).
#[cfg(windows)]
#[allow(non_upper_case_globals)]
#[no_mangle]
#[used]
pub static NvOptimusEnablement: u32 = 1;
#[cfg(windows)]
#[allow(non_upper_case_globals)]
#[no_mangle]
#[used]
pub static AmdPowerXpressRequestHighPerformance: i32 = 1;

fn main() -> eframe::Result {
    if std::env::args_os().nth(1).is_some_and(|arg| arg == kinetic_pdf::signing::HELPER_FLAG) {
        std::process::exit(kinetic_pdf::signing::service::run());
    }
    // The app starts this exe again to draw pages in parallel; see helper.rs.
    if std::env::args_os().nth(1).is_some_and(|arg| arg == kinetic_pdf::helper::FLAG) {
        kinetic_pdf::helper::run();
        return Ok(());
    }
    // ...and to make a copy of a file to draw from; see merge.rs.
    if std::env::args_os().nth(1).is_some_and(|arg| arg == kinetic_pdf::merge::FLAG) {
        std::process::exit(kinetic_pdf::merge::run_copy(std::env::args_os().skip(2)));
    }

    // `kinetic-pdf.exe some.pdf` opens that file, which is also what Windows
    // does when the exe is used through "Open with".
    let initial = std::env::args_os().nth(1).map(std::path::PathBuf::from);

    // The exe's own icon comes from assets/icon.ico via build.rs; the window
    // and taskbar need theirs set at runtime. Raw RGBA, so there's nothing to
    // decode. Regenerate both with assets/make-icon.ps1.
    let icon = egui::IconData {
        rgba: include_bytes!("../assets/icon-128.rgba").to_vec(),
        width: 128,
        height: 128,
    };

    let mut options = eframe::NativeOptions {
        renderer: eframe::Renderer::Glow,
        viewport: egui::ViewportBuilder::default()
            .with_title("Kinetic PDF")
            .with_inner_size([1400.0, 900.0])
            .with_drag_and_drop(true)
            .with_icon(icon),
        ..Default::default()
    };
    // Annotations drawn on the GPU (app/gpu.rs) smooth the edges of their
    // filled shapes by multisampling, and some clips go through the stencil.
    options.multisampling = 4;
    options.stencil_buffer = 8;
    // On, as people use it. The benchmark can turn it off to see what the
    // frame rate was hiding, and reports which it measured.
    // A benchmark run opens behind whatever the user is doing rather than
    // taking the focus from it.
    let benchmark = std::env::vars_os().any(|(key, _)| key.to_string_lossy().starts_with("KINETIC_PDF_") && key.to_string_lossy().ends_with("_BENCH"));
    if benchmark {
        options.viewport = options.viewport.with_active(false);
    }
    options.glow_options.vsync = app::vsync();

    eframe::run_native(
        "Kinetic PDF",
        options,
        Box::new(move |cc| {
            let app = app::App::new(cc, initial);
            #[cfg(all(windows, feature = "mcp"))]
            let app = { let mut app = app; app.observe_assistant_profile(); app };
            Ok(Box::new(app))
        }),
    )
}
