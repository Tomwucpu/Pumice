//! 构建脚本：
//! 1. 将内置 MathJax 脚本按 deflate 压缩后编入可执行文件，运行时按需解压；
//! 2. 在 Windows 目标上用 Windows SDK `rc.exe` 编译应用图标资源（ID 1），供资源管理器与 GPUI 窗口类自动加载。

use std::{
    env, fs,
    io::Write,
    path::{Path, PathBuf},
    process::Command,
};

use flate2::{Compression, write::DeflateEncoder};

fn collect_js(dir: &Path, out: &mut Vec<PathBuf>) -> std::io::Result<()> {
    let mut entries = fs::read_dir(dir)?
        .map(|entry| entry.map(|entry| entry.path()))
        .collect::<std::io::Result<Vec<_>>>()?;
    entries.sort();
    for path in entries {
        if path.is_dir() {
            collect_js(&path, out)?;
        } else if path.extension().and_then(|ext| ext.to_str()) == Some("js") {
            out.push(path);
        }
    }
    Ok(())
}

fn main() -> std::io::Result<()> {
    let manifest = env::var_os("CARGO_MANIFEST_DIR").expect("Cargo 提供项目目录");
    let out_dir = PathBuf::from(env::var_os("OUT_DIR").expect("Cargo 提供输出目录"));
    let root = Path::new(&manifest).join("assets/math");
    println!("cargo:rerun-if-changed=assets/math");

    let blob_dir = out_dir.join("math_js");
    fs::create_dir_all(&blob_dir)?;

    let mut files = Vec::new();
    collect_js(&root, &mut files)?;

    let mut table = String::from("match name {\n");
    for (index, path) in files.iter().enumerate() {
        let name = path
            .strip_prefix(&root)
            .expect("路径位于 assets/math 内")
            .to_string_lossy()
            .replace('\\', "/");
        let raw = fs::read(path)?;
        let mut encoder = DeflateEncoder::new(Vec::with_capacity(raw.len() / 4), Compression::best());
        encoder.write_all(&raw)?;
        let compressed = encoder.finish()?;

        let blob_path = blob_dir.join(format!("{index:03}.deflate"));
        fs::write(&blob_path, compressed)?;
        table.push_str(&format!(
            "{name:?} => Some(include_bytes!({blob:?})),\n",
            blob = blob_path.to_string_lossy(),
        ));
    }
    table.push_str("_ => None,\n}\n");
    fs::write(out_dir.join("math_assets.rs"), table)?;

    compile_windows_icon(Path::new(&manifest), &out_dir)?;
    Ok(())
}

fn find_rc_exe() -> Option<PathBuf> {
    if let Ok(output) = Command::new("where.exe").arg("rc.exe").output()
        && output.status.success()
    {
        if let Some(first) = String::from_utf8_lossy(&output.stdout).lines().next() {
            let path = PathBuf::from(first.trim());
            if path.is_file() {
                return Some(path);
            }
        }
    }

    let arch = match env::var("CARGO_CFG_TARGET_ARCH").as_deref() {
        Ok("x86_64") => "x64",
        Ok("x86") => "x86",
        Ok("aarch64") => "arm64",
        _ => "x64",
    };

    if let (Some(sdk_dir), Some(sdk_ver)) = (
        env::var_os("WindowsSdkDir"),
        env::var_os("WindowsSDKVersion"),
    ) {
        let ver = sdk_ver.to_string_lossy();
        let ver = ver.trim_end_matches(['\\', '/']);
        let candidate = PathBuf::from(sdk_dir)
            .join("bin")
            .join(ver)
            .join(arch)
            .join("rc.exe");
        if candidate.is_file() {
            return Some(candidate);
        }
    }

    let mut candidates = Vec::new();
    for env_key in ["ProgramFiles(x86)", "ProgramFiles"] {
        let Some(base) = env::var_os(env_key) else {
            continue;
        };
        let bin_dir = PathBuf::from(base).join("Windows Kits/10/bin");
        let Ok(entries) = fs::read_dir(bin_dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let candidate = entry.path().join(arch).join("rc.exe");
            if candidate.is_file() {
                candidates.push(candidate);
            }
        }
    }
    candidates.sort();
    candidates.pop()
}

fn compile_windows_icon(manifest: &Path, out_dir: &Path) -> std::io::Result<()> {
    if env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return Ok(());
    }

    let app_assets = manifest.join("assets/app");
    let rc_file = app_assets.join("pumice.rc");
    let ico_file = app_assets.join("pumice.ico");
    println!("cargo:rerun-if-changed=assets/app/pumice.rc");
    println!("cargo:rerun-if-changed=assets/app/pumice.ico");

    let rc_exe = find_rc_exe().expect("未找到 Windows SDK rc.exe，请安装 Windows 10/11 SDK");
    let res_path = out_dir.join("pumice.res");
    let status = Command::new(&rc_exe)
        .current_dir(&app_assets)
        .args(["/nologo", "/fo"])
        .arg(&res_path)
        .arg(&rc_file)
        .status()?;
    assert!(
        status.success(),
        "编译应用图标资源失败（rc.exe: {}，ico: {}）",
        rc_exe.display(),
        ico_file.display()
    );
    println!("cargo:rustc-link-arg-bins={}", res_path.display());
    Ok(())
}
