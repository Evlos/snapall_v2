fn main() {
    println!("cargo:rerun-if-changed=resources/windows/snapall.rc");
    println!("cargo:rerun-if-changed=resources/windows/appicon.ico");
    embed_resource::compile(
        "resources/windows/snapall.rc",
        embed_resource::ParamsIncludeDirs(["resources/windows"]),
    )
    .manifest_optional()
    .unwrap();
}
