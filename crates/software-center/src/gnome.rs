//! What GNOME's Shell asks of the Software Center over D-Bus:
//! `zoi-software-center --serve`. The bus starts it when something is asked,
//! and it ends soon after. It opens no window itself, but starts the program
//! again for that.

pub mod details;
pub mod search;

use std::process::{Command, Stdio};
use std::sync::mpsc::channel;
use std::time::Duration;

use anyhow::{Context as _, Result};
use clap::ValueEnum;
use zbus::connection::Builder;

use crate::app::Options;

/// How long it stays after it was asked something last.
const IDLE: Duration = Duration::from_mins(1);

/// What can be served.
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum Service {
    /// Software that is not installed, for the search in the overview
    Search,
    /// The page of an application, for "App Details" in its menu
    AppDetails
}

/// Serves `service` until nothing is asked any more.
///
/// # Errors
///
/// Returns an error if there is no session bus, or another one serves it.
pub fn serve(service: Service, options: &Options) -> Result<()> {
    let (tell, told) = channel();
    let connection = zbus::block_on(async {
        let bus = Builder::session();
        let bus = match service {
            Service::Search => {
                let search = search::Search::new(options.cache.clone(), tell);
                bus.serve_at(search::PATH, search).name(search::NAME)
            }
            Service::AppDetails => bus
                .serve_at(details::PATH, details::Details::new(tell))
                .name(details::NAME)
        };
        bus.build().await
    })
    .context("the session's D-Bus could not be used")?;
    while told.recv_timeout(IDLE).is_ok() {}
    drop(connection);
    Ok(())
}

/// Starts the program with `args`, on its own: it hands them over to the
/// window that is open, or opens one.
fn open_window(args: &[&str]) {
    let start = || -> Result<()> {
        let mut command = Command::new(std::env::current_exe()?);
        command
            .args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        // It must not end with this one.
        std::os::unix::process::CommandExt::process_group(&mut command, 0);
        let mut child = command.spawn()?;
        std::thread::spawn(move || child.wait());
        Ok(())
    };
    if let Err(e) = start() {
        eprintln!("The Software Center could not be started: {e:#}");
    }
}

/// The methods of the interface `served`, each with the types of what it takes
/// and then gives.
#[cfg(test)]
fn methods(
    served: &impl zbus::object_server::Interface
) -> Vec<(String, String)> {
    let mut text = String::new();
    served.introspect_to_writer(&mut text, 0);
    let quoted = |rest: &str| rest.split('"').next().map(str::to_string);
    text.split("<method name=\"")
        .skip(1)
        .filter_map(|method| {
            let types: Vec<String> =
                method.split("type=\"").skip(1).filter_map(quoted).collect();
            Some((quoted(method)?, types.join(" ")))
        })
        .collect()
}

/// A method as [`methods`] tells it.
#[cfg(test)]
fn own((name, types): (&str, &str)) -> (String, String) {
    (name.to_string(), types.to_string())
}
