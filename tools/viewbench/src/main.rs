mod core;
#[cfg(windows)]
mod runner;
#[cfg(windows)]
mod win_anim;
#[cfg(windows)]
mod win_dxgi;
#[cfg(windows)]
mod win_proc;
#[cfg(windows)]
mod win_wnd;

use std::path::PathBuf;

fn main() {
    let exe_dir = std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(|d| d.to_path_buf()))
        .unwrap_or_else(|| PathBuf::from("."));

    match core::parse_args(std::env::args().skip(1), &exe_dir) {
        Ok(core::ParseOutcome::Help) => {
            println!("{}", core::USAGE);
        }
        Ok(core::ParseOutcome::Args(args)) => {
            #[cfg(windows)]
            {
                if let Err(e) = runner::run_benchmark(&args) {
                    eprintln!("error: {e}");
                    std::process::exit(1);
                }
            }
            #[cfg(not(windows))]
            {
                let _ = args;
                eprintln!("viewbench requires Windows (DXGI Desktop Duplication / Win32).");
                std::process::exit(1);
            }
        }
        Err(e) => {
            eprintln!("error: {e}\n\n{}", core::USAGE);
            std::process::exit(2);
        }
    }
}
