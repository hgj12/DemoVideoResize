fn main() {
    println!("cargo:rerun-if-changed=assets/icon.ico");
    println!("cargo:rerun-if-changed=vendor/ffmpeg.gz");
    #[cfg(windows)]
    winresource::WindowsResource::new()
        .set_icon("assets/icon.ico")
        .set("ProductName", "Video Improver")
        .set("FileDescription", "Video Improver")
        .compile()
        .expect("embed Windows icon");
}
