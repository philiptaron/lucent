use std::path::Path;
use std::process::ExitCode;

use lucent::app::{self, Exit};
use lucent::{config, error, osd};

fn main() -> ExitCode {
    lucent::log::init();
    let args: Vec<String> = std::env::args().skip(1).collect();
    let config = match args.first().map(String::as_str) {
        None => config::load(),
        Some("--config") => match &args[1..] {
            [path] => config::load_given(Path::new(path)),
            _ => {
                error!("--config takes one argument, the config file's path");
                return ExitCode::FAILURE;
            }
        },
        Some("--default-config") => {
            // A reader that stops early (`| head`) is not a failure.
            let _ = std::io::Write::write_all(&mut std::io::stdout(), config::REFERENCE.as_bytes());
            return ExitCode::SUCCESS;
        }
        Some("osd") => {
            return match osd::run(&args[1..]) {
                Ok(()) => ExitCode::SUCCESS,
                Err(e) => {
                    error!("{e}");
                    ExitCode::FAILURE
                }
            };
        }
        // A typo must not start a daemon nobody asked for.
        Some(arg) => {
            error!("unknown argument `{arg}`; try --config, --default-config or osd");
            return ExitCode::FAILURE;
        }
    };
    match app::run(config) {
        // Another daemon holding the name is not Lucent's failure.
        Ok(Exit::Done | Exit::NameTaken) => ExitCode::SUCCESS,
        Err(e) => {
            error!("{e}");
            ExitCode::FAILURE
        }
    }
}
