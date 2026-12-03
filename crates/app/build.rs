//! Bundles rclone with DriveCraft.
//!
//! This script downloads a fixed rclone release for the build target
//! (not for the build computer), and verifies its SHA-256 checksum.
//! It gives the path of the binary to the compiler as
//! `DRIVECRAFT_BUILD_RCLONE`. `cargo run` uses that binary.
//! A release package copies that binary next to the DriveCraft binary.
//!
//! For an offline build, set `DRIVECRAFT_RCLONE_BIN` to a local rclone
//! binary. The script then copies that file and downloads nothing.

use std::env;
use std::fs;
use std::io::{Cursor, Read};
use std::path::{Path, PathBuf};

use sha2::{Digest, Sha256};

/// The bundled rclone release. Update this together with `RCLONE_SHA256`.
const RCLONE_VERSION: &str = "v1.76.0";
const BASE_URL: &str = "https://downloads.rclone.org";

/// Pinned SHA-256 checksums for `RCLONE_VERSION` from the PGP-signed official
/// `SHA256SUMS` file, so the build does not rely solely on a checksum fetched
/// from the same host as the archive.
const RCLONE_SHA256: &[(&str, &str)] = &[
    (
        "freebsd-386",
        "3bd27243a9a4c116961138b0399c00f81bb86b15dd643b0362608b679c8c731d",
    ),
    (
        "freebsd-amd64",
        "7458bfd24c51f705565d29b7e29598e9ef527b41d0944fa3142633dbd84d6ab1",
    ),
    (
        "linux-386",
        "ac5a696aff30c2806475d7c9ae6bbb4eeda47067e5add32448bf33db54552a09",
    ),
    (
        "linux-amd64",
        "b00f00b3266c3764413afe599d3ec316f6f43b3e0ea8a0bc1d186d2133e46df7",
    ),
    (
        "linux-arm64",
        "ee169016675e23a69d77240565133ff7dbc9b33d16fa8f7053d4af39f1eaeb78",
    ),
    (
        "netbsd-386",
        "487a8996b13df4c1016d8275d7c4a4c6f9e199eb5a63ea734b24b68a5ba1c803",
    ),
    (
        "netbsd-amd64",
        "cd1f3def306101874c6cfe08f36db8ba64ddacd76735f77077897347de876b0f",
    ),
    (
        "openbsd-386",
        "1e76dde677544ecc3b879d667747a09450b0853fb93757dead454b5d7502a64b",
    ),
    (
        "openbsd-amd64",
        "2746209d29d33f1d68898e14aee10ed8d52054b3696df40c648afbb65e77e686",
    ),
    (
        "osx-amd64",
        "4f5835733d52b818340f97b1fc0348a70461534d123363a183ca2b660219595a",
    ),
    (
        "osx-arm64",
        "e72dc90b70f4947a7b72b61bde4a4fbba5777b2874fb448951ffdde67ebd0ab7",
    ),
    (
        "windows-386",
        "b9c8d062ff61e2addfc31c1981219d90f99e0012cba45b649f728082ad810d5c",
    ),
    (
        "windows-amd64",
        "8b4fd2737ade4e70c057ef4a49deb7cffe94b0fb9d7587c189d149823f21a1dc",
    ),
    (
        "windows-arm64",
        "c406c8a69a5a408e50624aa990fbb0a6266b3a4e83782a94de3cb96f50f86f10",
    ),
];

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-env-changed=DRIVECRAFT_RCLONE_BIN");
    println!("cargo:rustc-env=DRIVECRAFT_RCLONE_VERSION={RCLONE_VERSION}");

    let os = env::var("CARGO_CFG_TARGET_OS").unwrap();
    let arch = env::var("CARGO_CFG_TARGET_ARCH").unwrap();
    if os == "windows" {
        windows_resources();
    }
    let exe_name = if os == "windows" {
        "rclone.exe"
    } else {
        "rclone"
    };
    let out_dir = PathBuf::from(env::var("OUT_DIR").unwrap());

    let source = match env::var_os("DRIVECRAFT_RCLONE_BIN") {
        Some(path) => PathBuf::from(path),
        None => {
            let cached = out_dir.join(RCLONE_VERSION).join(exe_name);
            if !cached.is_file() {
                download(&platform(&os, &arch), exe_name, &cached);
            }
            cached
        }
    };

    assert!(
        source.is_file(),
        "rclone is missing at {}",
        source.display()
    );
    println!(
        "cargo:rustc-env=DRIVECRAFT_BUILD_RCLONE={}",
        source.display()
    );
}

fn platform(os: &str, arch: &str) -> String {
    let os = match os {
        "macos" => "osx",
        "linux" | "windows" | "freebsd" | "openbsd" | "netbsd" => os,
        _ => panic!("rclone has no build for {os}. Set DRIVECRAFT_RCLONE_BIN."),
    };
    let arch = match arch {
        "x86_64" => "amd64",
        "aarch64" => "arm64",
        "x86" => "386",
        _ => panic!("rclone has no build for {arch}. Set DRIVECRAFT_RCLONE_BIN."),
    };
    format!("{os}-{arch}")
}

fn download(platform: &str, exe_name: &str, dest: &Path) {
    let zip_name = format!("rclone-{RCLONE_VERSION}-{platform}.zip");
    let zip_url = format!("{BASE_URL}/{RCLONE_VERSION}/{zip_name}");
    let expected = RCLONE_SHA256
        .iter()
        .find(|(p, _)| *p == platform)
        .map(|(_, hash)| *hash)
        .unwrap_or_else(|| {
            panic!("no pinned SHA-256 for {zip_name}. Update RCLONE_SHA256 or set DRIVECRAFT_RCLONE_BIN.")
        });

    let zip = get(&zip_url);
    let actual: String = Sha256::digest(&zip)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    assert_eq!(actual, expected, "the checksum of {zip_name} is wrong");

    let mut archive = zip::ZipArchive::new(Cursor::new(zip)).expect("invalid rclone zip");
    let mut binary = Vec::new();
    for i in 0..archive.len() {
        let mut entry = archive.by_index(i).unwrap();
        let matches = entry
            .name()
            .is_ok_and(|n| n.rsplit('/').next() == Some(exe_name));
        if matches {
            entry.read_to_end(&mut binary).unwrap();
            break;
        }
    }
    assert!(!binary.is_empty(), "{exe_name} is not in {zip_name}");

    fs::create_dir_all(dest.parent().unwrap()).unwrap();
    let tmp = dest.with_extension("part");
    fs::write(&tmp, &binary).unwrap();
    make_executable(&tmp);
    fs::rename(&tmp, dest).unwrap();
}

fn get(url: &str) -> Vec<u8> {
    ureq::get(url)
        .call()
        .unwrap_or_else(|e| {
            panic!("cannot download {url}: {e}. Set DRIVECRAFT_RCLONE_BIN for an offline build.")
        })
        .body_mut()
        .with_config()
        .limit(300 * 1024 * 1024)
        .read_to_vec()
        .unwrap_or_else(|e| panic!("cannot read {url}: {e}"))
}

#[cfg(unix)]
fn make_executable(path: &Path) {
    use std::os::unix::fs::PermissionsExt;
    fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
}

#[cfg(not(unix))]
fn make_executable(_path: &Path) {}

/// Gives DriveCraft.exe its icon, and the name and the version that
/// Explorer and the crash reports of Windows show. Without them, Windows
/// shows a default icon and the version 0.0.0.0.
fn windows_resources() {
    println!("cargo:rerun-if-changed=assets/DriveCraft.ico");
    let mut res = winresource::WindowsResource::new();
    res.set_icon("assets/DriveCraft.ico")
        .set("ProductName", "DriveCraft")
        .set("FileDescription", "DriveCraft")
        .set("CompanyName", "Fabrizio Balliano")
        .set("LegalCopyright", "MIT or Apache-2.0");
    if let Err(e) = res.compile() {
        panic!("cannot embed the icon and the version of DriveCraft.exe: {e}");
    }
}
