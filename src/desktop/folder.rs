//! Native folder selection runs off the terminal and playback threads.
use anyhow::Result;
use std::path::PathBuf;

#[cfg(windows)]
pub fn choose(initial: PathBuf) -> Result<Option<PathBuf>> {
    use windows::Win32::{
        Foundation::ERROR_CANCELLED,
        System::Com::{
            CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx,
            CoTaskMemFree, CoUninitialize,
        },
        UI::Shell::{
            FOS_FORCEFILESYSTEM, FOS_PATHMUSTEXIST, FOS_PICKFOLDERS, FileOpenDialog,
            IFileOpenDialog, IShellItem, SHCreateItemFromParsingName, SIGDN_FILESYSPATH,
        },
    };
    use windows::core::{HSTRING, w};

    struct Apartment;
    impl Drop for Apartment {
        fn drop(&mut self) {
            unsafe { CoUninitialize() }
        }
    }

    // This worker owns its COM apartment. Release the shell objects before
    // uninitializing, including on cancellation and early error returns.
    unsafe {
        CoInitializeEx(None, COINIT_APARTMENTTHREADED).ok()?;
        let _apartment = Apartment;
        let dialog: IFileOpenDialog = CoCreateInstance(&FileOpenDialog, None, CLSCTX_INPROC_SERVER)?;
        dialog.SetTitle(w!("Download folder"))?;
        dialog.SetOptions(dialog.GetOptions()? | FOS_PICKFOLDERS | FOS_FORCEFILESYSTEM | FOS_PATHMUSTEXIST)?;
        if let Some(parent) = initial.ancestors().find(|p| p.is_dir()) {
            let item: windows::core::Result<IShellItem> =
                SHCreateItemFromParsingName(&HSTRING::from(parent.as_os_str()), None);
            if let Ok(item) = item {
                let _ = dialog.SetFolder(&item);
            }
        }
        if let Err(error) = dialog.Show(None) {
            if error.code() == ERROR_CANCELLED.to_hresult() {
                return Ok(None);
            }
            return Err(error.into());
        }
        let name = dialog.GetResult()?.GetDisplayName(SIGDN_FILESYSPATH)?;
        let path = name.to_string();
        CoTaskMemFree(Some(name.0.cast()));
        Ok(Some(PathBuf::from(path?)))
    }
}

#[cfg(target_os = "linux")]
pub fn choose(initial: PathBuf) -> Result<Option<PathBuf>> {
    use anyhow::Context;
    use std::os::unix::ffi::OsStringExt;

    // Keep GTK on the main thread of the existing desktop companion.
    let helper = crate::session::helper_path(&std::env::current_exe()?);
    let mut command = std::process::Command::new(helper);
    command.arg("--choose-folder");
    if let Some(parent) = initial.ancestors().find(|p| p.is_dir()) {
        command.arg(parent);
    }
    let output = command.output().context("Could not start mtui-sign-in")?;
    anyhow::ensure!(output.status.success(), "Cannot open the folder chooser. Check your desktop display and MTUI installation.");
    Ok((!output.stdout.is_empty()).then(|| PathBuf::from(std::ffi::OsString::from_vec(output.stdout))))
}

#[cfg(not(any(windows, target_os = "linux")))]
pub fn choose(_: PathBuf) -> Result<Option<PathBuf>> {
    anyhow::bail!("Enter the download folder manually on this platform.")
}
