#![warn(clippy::all, rust_2018_idioms)]

mod app;
mod chat_view;
mod cli;
mod containers;
mod events;
mod fonts;
mod history;
mod links;
mod log_follow;
mod persistence;
mod ports;
mod procs;
mod project_env;
mod session;
mod settings;
mod tabs;
mod theme;
mod workflows;

// GUI-independent domain modules live in `repterm-core`. Re-export them at the
// binary crate root so existing `crate::<module>` paths keep resolving.
pub use repterm_core::blocks;
pub use repterm_core::command_preview;
pub use repterm_core::diagnostics;
pub use repterm_core::exec;
pub use repterm_core::gitinfo;
pub use repterm_core::jobs;
pub use repterm_core::live_session;
pub use repterm_core::llm;
pub use repterm_core::manpages;
pub use repterm_core::notifications;
pub use repterm_core::recording;
pub use repterm_core::safe_fs;
pub use repterm_core::sandbox;
pub use repterm_core::shell;
pub use repterm_core::ssh;
pub use repterm_core::test_results;
pub use repterm_core::tools;

fn main() -> eframe::Result {
    // Parse once before any GUI setup. Workflow import/export is headless and
    // must run first; `--help`/`--version` keep the perf and release smoke
    // tests off the display path.
    let workspace = match cli::parse(std::env::args().skip(1)) {
        Ok(cli::CliCommand::Workflow(command)) => std::process::exit(workflows::run(command)),
        Ok(cli::CliCommand::Help) => {
            print_usage();
            return Ok(());
        }
        Ok(cli::CliCommand::Version) => {
            print_version();
            return Ok(());
        }
        Ok(cli::CliCommand::Launch { workspace }) => workspace,
        Err(error) => {
            if let Some(message) = error.message() {
                eprintln!("{message}");
            }
            if error.shows_workflow_usage() {
                workflows::print_usage();
            }
            std::process::exit(2);
        }
    };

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
        Box::new(move |cc| Ok(Box::new(app::App::new(cc, workspace)?))),
    )
}

fn print_version() {
    println!("repterm {}", env!("CARGO_PKG_VERSION"));
}

fn print_usage() {
    println!(
        "repterm {}\n\nUsage: repterm [-h|--help] [-V|--version] [--workspace NAME]\n\
         \x20      repterm workflow <import|export> <file> [name]\n\n\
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
