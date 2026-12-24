#[allow(
    clippy::disallowed_methods,
    reason = "build-time source discovery requires the host filesystem"
)]
#[path = "build_support/provenance.rs"]
mod provenance;
fn main() {
    provenance::emit();
    mark_missing_windows_key_exchange();
}

/// libssh2 on Windows offers ECDH key exchange only when `cc` was given
/// `LIBSSH2_ECDSA_WINCNG`. A published crate cannot pass it on, so record its
/// absence for the failure message.
fn mark_missing_windows_key_exchange() {
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }
    let target = std::env::var("TARGET").unwrap_or_default();
    let underscored = target.replace('-', "_");
    let names = [
        format!("CFLAGS_{target}"),
        format!("CFLAGS_{underscored}"),
        "TARGET_CFLAGS".to_owned(),
        "CFLAGS".to_owned(),
    ];
    let mut set = false;
    for name in names {
        println!("cargo:rerun-if-env-changed={name}");
        set |= std::env::var(name).is_ok_and(|flags| flags.contains("LIBSSH2_ECDSA_WINCNG"));
    }
    if !set {
        println!("cargo:rustc-env=GWZ_LIBSSH2_ECDSA_WINCNG_MISSING=1");
    }
}
