//! Embeds the icon into the Windows executable.

fn main() {
    println!("cargo:rerun-if-changed=../../packaging/icons/ssh-connect.ico");
    #[cfg(windows)]
    if let Err(err) = winresource::WindowsResource::new()
        .set_icon("../../packaging/icons/ssh-connect.ico")
        .compile()
    {
        println!("cargo:warning=icon not embedded: {err}");
    }
}
