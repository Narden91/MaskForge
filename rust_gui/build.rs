use std::env;
use std::path::{Path, PathBuf};
use std::process::Command;

fn parse_version_dir(name: &str) -> Vec<u64> {
    name.split('.')
        .map(|part| part.parse::<u64>().unwrap_or(0))
        .collect()
}

fn find_rc_exe(arch_subdir: &str) -> Option<PathBuf> {
    if let Some(path_var) = env::var_os("PATH") {
        for dir in env::split_paths(&path_var) {
            let candidate = dir.join("rc.exe");
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }

    let mut roots: Vec<PathBuf> = Vec::new();
    if let Some(pf86) = env::var_os("ProgramFiles(x86)") {
        roots.push(PathBuf::from(pf86));
    }
    if let Some(pf) = env::var_os("ProgramFiles") {
        roots.push(PathBuf::from(pf));
    }
    roots.push(PathBuf::from(r"C:\Program Files (x86)"));

    let mut candidates: Vec<(Vec<u64>, PathBuf)> = Vec::new();
    for root in roots {
        let bin_dir = root.join(r"Windows Kits\10\bin");
        let Ok(entries) = std::fs::read_dir(&bin_dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if !path.is_dir() {
                continue;
            }
            let rc = path.join(arch_subdir).join("rc.exe");
            if rc.is_file() {
                let ver = entry
                    .file_name()
                    .to_str()
                    .map(parse_version_dir)
                    .unwrap_or_default();
                candidates.push((ver, rc));
            }
        }
    }

    candidates.sort_by(|a, b| a.0.cmp(&b.0));
    candidates.pop().map(|(_, p)| p)
}

fn main() {
    println!("cargo:rerun-if-changed=assets/maskforge.rc");
    println!("cargo:rerun-if-changed=assets/maskforge.ico");
    println!("cargo:rerun-if-changed=assets/maskforge.manifest");

    if env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }

    let manifest_dir = PathBuf::from(env::var_os("CARGO_MANIFEST_DIR").expect("CARGO_MANIFEST_DIR"));
    let out_dir = PathBuf::from(env::var_os("OUT_DIR").expect("OUT_DIR"));

    let rc_input = manifest_dir.join("assets").join("maskforge.rc");
    let res_output = out_dir.join("maskforge.res");

    let arch_subdir = match env::var("CARGO_CFG_TARGET_ARCH").as_deref() {
        Ok("x86") => "x86",
        Ok("aarch64") => "arm64",
        _ => "x64",
    };

    let rc_exe = find_rc_exe(arch_subdir).unwrap_or_else(|| {
        panic!(
            "Could not locate Windows SDK rc.exe in PATH or Windows Kits\\10\\bin\\*\\{}\\rc.exe",
            arch_subdir
        );
    });

    let status = Command::new(&rc_exe)
        .arg("/nologo")
        .arg("/fo")
        .arg(&res_output)
        .arg(&rc_input)
        .status()
        .unwrap_or_else(|e| panic!("Failed to execute {}: {}", rc_exe.display(), e));

    assert!(
        status.success(),
        "rc.exe ({}) failed with status {} compiling {}",
        rc_exe.display(),
        status,
        Path::new(&rc_input).display()
    );

    println!("cargo:rustc-link-arg-bins={}", res_output.display());
}
