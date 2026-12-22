// The VS Code run-without-debugging launcher waits for a console target.
// The release executable must remain a windowed application.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod accounts;
mod system;
mod ui;
mod uninstall;
mod update;
mod visuals;

fn main() {
    let mut args = std::env::args_os().skip(1);
    let result = match args.next().as_deref().and_then(|arg| arg.to_str()) {
        None => return launch(),
        #[cfg(debug_assertions)]
        Some("--vscode-preview") if args.next().is_none() => return launch(),
        Some(command @ ("--pause-updates" | "--reschedule-updates" | "--change-windows-pause")) => {
            match args.next().and_then(|n| n.to_str()?.parse::<u32>().ok()) {
                Some(days) if args.next().is_none() => {
                    let change = match command {
                        "--reschedule-updates" => system::UpdateChange::Reschedule(days),
                        "--change-windows-pause" => system::UpdateChange::ChangeWindowsPause(days),
                        _ => system::UpdateChange::Pause(days),
                    };
                    system::change_pause(change)
                }
                _ => Err(87),
            }
        }
        Some("--resume-updates") if args.next().is_none() => {
            system::change_pause(system::UpdateChange::Resume)
        }
        Some("--clear-windows-identity") => {
            match args.next().and_then(|v| v.to_str()?.parse().ok()) {
                Some(expected) if args.next().is_none() => {
                    accounts::clear_windows_identity(expected)
                }
                _ => Err(87),
            }
        }
        Some("--force-remove-machine-app") => {
            let params: Vec<_> = args.collect();
            uninstall::force_machine(&params)
        }
        Some(_) => Err(87),
    };
    std::process::exit(result.err().unwrap_or_default() as i32);
}

fn launch() {
    if let Err(error) = ui::run() {
        ui::show_error(&format!("无法打开 Stele（{error}）"));
    }
}
