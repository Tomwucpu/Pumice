//! 将内置 MathJax 脚本按 deflate 压缩后编入可执行文件，运行时按需解压。

use std::{
    env, fs,
    io::Write,
    path::{Path, PathBuf},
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
    fs::write(out_dir.join("math_assets.rs"), table)
}
