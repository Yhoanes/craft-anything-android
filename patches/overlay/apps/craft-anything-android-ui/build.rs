fn main() {
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("android") {
        println!("cargo:rustc-cdylib-link-arg=-Wl,-u,ANativeActivity_onCreate");
        println!("cargo:rustc-cdylib-link-arg=-landroid");
    }
}
