//! Puts the icon and the version into the Windows program. Nothing to do elsewhere.

fn main() {
    println!("cargo:rerun-if-changed=assets/icon.ico");
    #[cfg(windows)]
    if std::env::var_os("CARGO_CFG_WINDOWS").is_some() {
        let mut resource = winresource::WindowsResource::new();
        resource.set_icon_with_id("assets/icon.ico", "1");
        resource.set("ProductName", "Genki Arcade").set("FileDescription", "Genki Arcade");
        if let Err(e) = resource.compile() {
            println!("cargo:warning=no icon in the program: {e}");
        }
    }
}
