fn main() {
    println!("cargo:rerun-if-changed=shaders/detile.comp");
    println!("cargo:rerun-if-env-changed=VICTORY_VK_SPIRV");
    if std::env::var_os("CARGO_FEATURE_BACKEND").is_none() {
        return;
    }
    let out = std::path::PathBuf::from(std::env::var_os("OUT_DIR").unwrap()).join("detile.spv");
    if let Some(path) = std::env::var_os("VICTORY_VK_SPIRV") {
        println!("cargo:rerun-if-changed={}", std::path::Path::new(&path).display());
        std::fs::copy(path, out).expect("prebuilt detile SPIR-V");
    } else {
        let status = std::process::Command::new("glslangValidator")
            .args(["-V", "--target-env", "vulkan1.1", "shaders/detile.comp", "-o"])
            .arg(out).status().expect("glslangValidator required for direct-vulkan feature");
        assert!(status.success(), "detile shader compilation");
    }
}
