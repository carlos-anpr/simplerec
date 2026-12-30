fn main() {
    let config = slint_build::CompilerConfiguration::new().with_style("fluent".into());
    slint_build::compile_with_config("ui/app.slint", config).expect("la interfaz no compila");
    println!("cargo:rerun-if-changed=assets/icono.ico");
    let mut recursos = winresource::WindowsResource::new();
    recursos.set("ProductName", "SimpleRec").set("FileDescription", "SimpleRec").set_language(0x0C0A);
    if std::path::Path::new("assets/icono.ico").exists() {
        recursos.set_icon("assets/icono.ico");
    }
    recursos.compile().expect("no se pudieron incrustar los recursos");
}
