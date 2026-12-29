use std::{ffi::OsString, path::PathBuf};

pub const HELP: &str = "ZAP web server

Usage:
  zap-server serve [--config PATH]   Start the HTTP or HTTPS server
  zap-server check [--config PATH]   Validate configuration and local files
  zap-server --help                  Show this help
  zap-server --version               Print the version

The default configuration is zap.toml in the current directory.
Use -c for --config. A bare configuration path also starts the server.";

pub enum Command {
    Serve(PathBuf),
    Check(PathBuf),
    Help,
    Version,
}

pub fn parse(args: impl IntoIterator<Item = OsString>) -> Result<Command, String> {
    let mut args = args.into_iter().peekable();
    let command = match args.peek().and_then(|arg| arg.to_str()) {
        Some("help" | "--help" | "-h") => {
            args.next();
            if args.next().is_some() {
                return Err("Unexpected arguments after help".into());
            }
            return Ok(Command::Help);
        }
        Some("version" | "--version" | "-V") => {
            args.next();
            if args.next().is_some() {
                return Err("Unexpected arguments after version".into());
            }
            return Ok(Command::Version);
        }
        Some("check") => {
            args.next();
            Command::Check
        }
        Some("serve") => {
            args.next();
            Command::Serve
        }
        _ => Command::Serve,
    };
    let path = match args.next() {
        None => PathBuf::from("zap.toml"),
        Some(flag) if flag == "--help" || flag == "-h" => {
            if args.next().is_some() {
                return Err("Unexpected arguments after help".into());
            }
            return Ok(Command::Help);
        }
        Some(flag) if flag == "--config" || flag == "-c" => {
            let value = args.next().ok_or("Missing path after --config")?;
            if value.is_empty() || value.to_string_lossy().starts_with('-') {
                return Err("Expected a configuration path after --config".into());
            }
            value.into()
        }
        Some(path) if path.to_string_lossy().starts_with('-') => {
            return Err(format!("Unknown option {}", path.to_string_lossy()));
        }
        Some(path) => path.into(),
    };
    if args.next().is_some() {
        return Err("Expected a single configuration path".into());
    }
    Ok(command(path))
}
