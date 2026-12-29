use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Command;

use windows::core::{Result, HSTRING};
use windows::Win32::Foundation::HWND;
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoTaskMemFree, CoUninitialize, CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED,
};
use windows::Win32::UI::Shell::{
    FileOpenDialog, IFileOpenDialog, IShellItem, SHCreateItemFromParsingName, FOS_FORCEFILESYSTEM, FOS_PICKFOLDERS,
    SIGDN_FILESYSPATH,
};
use windows::Win32::UI::WindowsAndMessaging::GetForegroundWindow;

/// Open the chooser at `start` and return at once. `done` runs with the
/// folder, if one is picked, on a thread of the chooser's own, so the
/// picture keeps running behind it.
pub fn choose(message: &str, start: &Path, done: impl Fn(PathBuf) + Send + 'static) {
    // The app's own window, since its button was just clicked. Owned by it, the chooser stays in
    // front of it, also when the window is held above all others.
    // SAFETY: takes nothing and returns a handle or null.
    let owner = unsafe { GetForegroundWindow() }.0 as usize;
    let (message, start) = (HSTRING::from(message), HSTRING::from(start));
    let spawned = std::thread::Builder::new().name("folder-chooser".into()).spawn(move || {
        // SAFETY: gives this thread, which has set up no other, the apartment dialogs need. It is
        // taken down only after every object made in it is gone.
        if let Err(e) = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) }.ok() {
            log::warn!("folder chooser: {e}");
            return;
        }
        // An error is also how the user closing the chooser is reported.
        match pick(&message, &start, HWND(owner as *mut _)) {
            Ok(path) => done(path),
            Err(e) => log::info!("no folder chosen: {e}"),
        }
        // SAFETY: balances the call above.
        unsafe { CoUninitialize() };
    });
    if let Err(e) = spawned {
        log::warn!("folder chooser: {e}");
    }
}

fn pick(message: &HSTRING, start: &HSTRING, owner: HWND) -> Result<PathBuf> {
    // SAFETY: COM calls on objects created here, on the thread they were created on. The path is
    // handed over as a string, copied and then freed once.
    unsafe {
        let dialog: IFileOpenDialog = CoCreateInstance(&FileOpenDialog, None, CLSCTX_INPROC_SERVER)?;
        dialog.SetOptions(dialog.GetOptions()? | FOS_PICKFOLDERS | FOS_FORCEFILESYSTEM)?;
        dialog.SetTitle(message)?;
        // The folder may not exist yet; the chooser then opens where it last was.
        if let Ok(item) = SHCreateItemFromParsingName::<_, _, IShellItem>(start, None) {
            dialog.SetFolder(&item)?;
        }
        dialog.Show(Some(owner))?;
        let path = dialog.GetResult()?.GetDisplayName(SIGDN_FILESYSPATH)?;
        let chosen = path.to_hstring();
        CoTaskMemFree(Some(path.0 as *const _));
        Ok(PathBuf::from(chosen.to_os_string()))
    }
}

/// Show a folder in File Explorer.
pub fn open(dir: &Path) {
    let _ = Command::new("explorer").arg(dir).spawn();
}

/// Show a file in File Explorer, selected in its folder.
pub fn reveal(file: &Path) {
    // Explorer reads its command line in a way of its own: the quotes go round the path alone.
    let _ = Command::new("explorer").raw_arg(format!("/select,\"{}\"", file.display())).spawn();
}
