//! Compiles the Quick Share protobuf definitions with a pure-Rust compiler
//! (protox), so no system `protoc` is needed on any platform.
fn main() -> Result<(), Box<dyn std::error::Error>> {
    const FILES: &[&str] = &[
        "proto/device_to_device_messages.proto",
        "proto/offline_wire_formats.proto",
        "proto/securegcm.proto",
        "proto/securemessage.proto",
        "proto/sharing_enums.proto",
        "proto/ukey.proto",
        "proto/wire_format.proto",
    ];
    println!("cargo:rerun-if-changed=proto");
    let fds = protox::compile(FILES, ["proto"])?;
    prost_build::Config::new().compile_fds(fds)?;
    Ok(())
}
