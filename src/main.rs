#![warn(clippy::all, rust_2018_idioms)]

mod app;
mod chat_view;
mod events;
mod exec;
mod fonts;
mod gitinfo;
mod links;
mod llm;
mod notifications;
mod persistence;
mod session;
mod settings;
mod shell;
mod tabs;
mod theme;
mod tools;

fn main() -> eframe::Result {
    // Keep the perf workflow's headless smoke test (`repterm --help`) from
    // starting a window on CI runners that have no display.
    if std::env::args_os()
        .skip(1)
        .any(|arg| arg.to_str() == Some("--help") || arg.to_str() == Some("-h"))
    {
        print_usage();
        return Ok(());
    }

    env_logger::init();

    // GUI launchers such as Nautilus provide no TERM. Shells need one to emit
    // OSC titles, which repterm uses to track the active directory.
    alacritty_terminal::tty::setup_env();

    let mut options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_inner_size([900.0, 600.0])
            .with_min_inner_size([320.0, 240.0])
            .with_transparent(true),
        // Let Ctrl+C/V/X reach the PTY; repterm uses Ctrl+Shift for clipboard.
        clipboard_shortcuts: false,
        ..Default::default()
    };
    let icon = eframe::icon_data::from_png_bytes(include_bytes!("../assets/repterm.png"))
        .map_err(|err| eframe::Error::AppCreation(Box::new(err)))?;
    options.viewport = options.viewport.with_icon(icon);
    // Release builds pick Vulkan first. On AMD Vega that corrupts text and
    // drops repaints. GL matches `WGPU_BACKEND=gl`, which renders correctly.
    #[cfg(target_os = "linux")]
    prefer_gl_unless_overridden(&mut options);

    eframe::run_native(
        "repterm",
        options,
        Box::new(|cc| Ok(Box::new(app::App::new(cc)?))),
    )
}

fn print_usage() {
    println!(
        "repterm {}\n\nUsage: repterm [--help]\n\n\
         A fast terminal emulator built with Rust, egui, and egui_term.\n\
         Set SHELL to choose the shell used by new tabs.",
        env!("CARGO_PKG_VERSION")
    );
}

/// Use GL on Linux unless `WGPU_BACKEND` already selects a backend.
#[cfg(target_os = "linux")]
fn prefer_gl_unless_overridden(options: &mut eframe::NativeOptions) {
    if let eframe::egui_wgpu::WgpuSetup::CreateNew(setup) = &mut options.wgpu_options.wgpu_setup {
        setup.instance_descriptor.backends =
            eframe::wgpu::Backends::from_env().unwrap_or(eframe::wgpu::Backends::GL);
    }
}
