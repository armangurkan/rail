//! Stamps the build time into the crate, so two builds of the same version can be told apart:
//! a daemon left running from an earlier build is then replaced by the newer client. Also sets
//! `cfg(rail_bundled_sqlite)` when this build compiles SQLite from source, the one SQLite whose
//! compile flags Rail sets.

use std::time::{SystemTime, UNIX_EPOCH};

fn main() {
    // `SOURCE_DATE_EPOCH` makes the build reproducible; exported for good, it gives every build
    // the same stamp, so rebuilds of one version no longer tell apart. The `rerun-if` lines keep
    // Cargo's default of rerunning this when a file in rail-core changes (where the daemon's
    // operations live), which keeps the stamp fresh, and add the environment variables. The
    // stamp is the time rail-core was last built, not the time of the final link.
    let from_env = std::env::var("SOURCE_DATE_EPOCH")
        .ok()
        .and_then(|value| value.trim().parse::<u64>().ok());
    let stamp = from_env.unwrap_or_else(|| {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |elapsed| elapsed.as_secs())
    });
    for line in [
        "cargo:rerun-if-changed=src",
        "cargo:rerun-if-changed=build.rs",
        "cargo:rerun-if-changed=Cargo.toml",
        "cargo:rerun-if-env-changed=SOURCE_DATE_EPOCH",
        "cargo:rerun-if-env-changed=LIBSQLITE3_SYS_USE_PKG_CONFIG",
        "cargo::rustc-check-cfg=cfg(rail_bundled_sqlite)",
    ] {
        println!("{line}");
    }
    println!("cargo:rustc-env=RAIL_BUILD={stamp}");
    if bundled_sqlite() {
        println!("cargo::rustc-cfg=rail_bundled_sqlite");
    }
}

/// Whether libsqlite3-sys compiles SQLite from source, so the `LIBSQLITE3_FLAGS` that
/// `.cargo/config.toml` sets reach it. libsqlite3-sys 0.40.0 links a system SQLite instead when
/// `LIBSQLITE3_SYS_USE_PKG_CONFIG` is set to anything but `0`, or when its `loadable_extension`
/// feature is on (its `build.rs:81-85`; `sqlcipher` without `bundled-sqlcipher` does too, lines
/// 86-98). Rail enables `bundled` (the root `Cargo.toml`) and none of those features, so the
/// variable alone decides, read here exactly as libsqlite3-sys reads it. When libsqlite3-sys is
/// upgraded, recheck its `build.rs` `main` and the features Rail enables on it
/// (`cargo tree --workspace -e features -i libsqlite3-sys`).
fn bundled_sqlite() -> bool {
    std::env::var_os("LIBSQLITE3_SYS_USE_PKG_CONFIG").is_none_or(|value| value == "0")
}
