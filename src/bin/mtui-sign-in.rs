#![cfg_attr(all(windows, not(test)), windows_subsystem = "windows")]

#[path = "../session/helper.rs"]
mod session_helper;
#[path = "../session/protocol.rs"]
mod protocol;

use std::path::PathBuf;

use anyhow::{Context, Result, bail};

const RECOVER_ARG: &str = "--recover-session";
const SILENT_ARG: &str = "--silent-session-renewal";
const PROFILE_ARG: &str = "--profile";

fn main() -> Result<()> {
    #[cfg(target_os = "linux")]
    if std::env::args_os().nth(1).as_deref() == Some(std::ffi::OsStr::new("--choose-folder")) {
        return choose_folder();
    }
    let (profile, recover, silent) = arguments()?;
    let header = session_helper::run(profile, recover, silent)?;
    println!("{header}");
    Ok(())
}

#[cfg(target_os = "linux")]
fn choose_folder() -> Result<()> {
    use gtk::prelude::*;
    use std::io::Write;
    use std::os::unix::ffi::OsStrExt;

    gtk::init().context("Cannot open the desktop display")?;
    let dialog = gtk::FileChooserNative::new(
        Some("Download folder"),
        None::<&gtk::Window>,
        gtk::FileChooserAction::SelectFolder,
        Some("Select folder"),
        Some("Cancel"),
    );
    if let Some(path) = std::env::args_os().nth(2) {
        dialog.set_current_folder(PathBuf::from(path));
    }
    if dialog.run() == gtk::ResponseType::Accept {
        let path = dialog.filename().context("Choose a local folder")?;
        std::io::stdout().write_all(path.as_os_str().as_bytes())?;
    }
    Ok(())
}

fn arguments() -> Result<(PathBuf, bool, bool)> {
    let mut args = std::env::args_os().skip(1);
    let mut profile = None;
    let mut recover = false;
    let mut silent = false;
    while let Some(arg) = args.next() {
        if arg == std::ffi::OsStr::new(PROFILE_ARG) {
            let value = args
                .next()
                .context("the sign-in helper needs a profile path")?;
            profile = Some(PathBuf::from(value));
        } else if arg == RECOVER_ARG {
            recover = true;
        } else if arg == SILENT_ARG {
            silent = true;
        } else {
            bail!("unknown sign-in helper argument: {}", arg.to_string_lossy());
        }
    }
    let profile = profile.context("the sign-in helper needs a profile path")?;
    Ok((profile, recover, silent))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn private_arguments_are_distinct() {
        assert_ne!(PROFILE_ARG, RECOVER_ARG);
    }
}
