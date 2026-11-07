fn main() {
    println!("cargo:rerun-if-changed=assets/nerve.ico");

    #[cfg(windows)]
    {
        let mut resource = winres::WindowsResource::new();
        resource.set_icon("assets/nerve.ico");
        resource
            .compile()
            .expect("failed to embed the Nerve Windows icon");
    }
}
