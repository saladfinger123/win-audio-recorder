use std::env;
use std::path::{Path, PathBuf};
use std::process::Command;

fn main() {
    println!("cargo:rerun-if-changed=assets/app.rc");
    println!("cargo:rerun-if-changed=assets/app.ico");
    println!("cargo:rerun-if-changed=assets/app-recording.ico");

    if env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }

    let manifest_dir = PathBuf::from(env::var("CARGO_MANIFEST_DIR").expect("CARGO_MANIFEST_DIR"));
    let rc_file = manifest_dir.join("assets").join("app.rc");
    let ico_file = manifest_dir.join("assets").join("app.ico");
    let rec_ico_file = manifest_dir.join("assets").join("app-recording.ico");
    if !rc_file.exists() || !ico_file.exists() || !rec_ico_file.exists() {
        panic!(
            "缺少应用图标资源文件：{} / {} / {}",
            rc_file.display(),
            ico_file.display(),
            rec_ico_file.display()
        );
    }

    let out_dir = PathBuf::from(env::var("OUT_DIR").expect("OUT_DIR"));
    let res_file = out_dir.join("app.res");

    let rc_exe = find_rc_exe().expect("未找到 Windows SDK 资源编译器 rc.exe");
    let status = Command::new(&rc_exe)
        .current_dir(&manifest_dir)
        .arg("/nologo")
        .arg("/fo")
        .arg(&res_file)
        .arg(&rc_file)
        .status()
        .unwrap_or_else(|e| panic!("执行 {} 失败：{e}", rc_exe.display()));

    assert!(
        status.success(),
        "rc.exe 编译资源失败（退出码 {:?}）",
        status.code()
    );

    println!("cargo:rustc-link-arg-bins={}", res_file.display());
}

fn find_rc_exe() -> Option<PathBuf> {
    if let Ok(path_var) = env::var("PATH") {
        for dir in env::split_paths(&path_var) {
            let candidate = dir.join("rc.exe");
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }

    let host_arch = match env::consts::ARCH {
        "aarch64" => "arm64",
        "x86_64" => "x64",
        "x86" => "x86",
        _ => "x64",
    };
    let arch_order = [host_arch, "x64", "arm64", "x86"];

    let pf86 = env::var_os("ProgramFiles(x86)").map(PathBuf::from)?;
    let kits_bin = pf86.join("Windows Kits").join("10").join("bin");
    let mut versions: Vec<PathBuf> = std::fs::read_dir(&kits_bin)
        .ok()?
        .filter_map(|entry| entry.ok().map(|e| e.path()))
        .filter(|p| p.is_dir())
        .collect();
    versions.sort_by(|a, b| b.cmp(a));

    for ver_dir in versions {
        for arch in arch_order {
            let candidate = ver_dir.join(arch).join("rc.exe");
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }

    let fallback = Path::new(r"C:\Program Files (x86)\Windows Kits\10\bin\x64\rc.exe");
    fallback.is_file().then(|| fallback.to_path_buf())
}
