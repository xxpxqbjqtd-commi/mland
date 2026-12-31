// 给 Windows 可执行文件加"像样软件"的资源：版本信息 + 图标。
//
// 为什么用 build.rs 直接调 windres：
//   不想为了一个 .rc 引入额外的 crate（winres/embed-resource）；
//   MinGW 自带 windres，编译成 COFF 目标文件后用 rustc-link-arg 交给链接器即可。
//
// v0.8.0：版本号不再写死在 app.rc 里——从 CARGO_PKG_VERSION 生成 @FILEVERSION@ / @VERSION@
// 后替换到 OUT_DIR 的临时 .rc，再把 OUT_DIR 与 manifest 目录都加进 include 路径（app.ico）。
//
// 注意：这里只解决"看起来是正规软件"（文件属性里有产品名/公司/版本/版权、资源管理器里有图标）。
// 真正消除 SmartScreen 的"未知发布者"需要代码签名证书，见 tools/sign.ps1。

use std::env;
use std::fs;
use std::path::PathBuf;
use std::process::Command;

fn main() {
    let manifest_dir = PathBuf::from(env::var("CARGO_MANIFEST_DIR").unwrap());
    let rc = manifest_dir.join("app.rc");
    let pkg_version = env::var("CARGO_PKG_VERSION").unwrap_or_else(|_| "0.0.0".to_string());
    // CARGO_PKG_VERSION 形如 "0.8.0"（或 "0.8.0-beta.1"）
    let mut nums: Vec<String> = pkg_version
        .split('.')
        .take(3)
        .map(|part| {
            part.chars()
                .take_while(|c| c.is_ascii_digit())
                .collect::<String>()
        })
        .collect();
    while nums.len() < 3 {
        nums.push("0".to_string());
    }
    for n in nums.iter_mut() {
        if n.is_empty() {
            *n = "0".to_string();
        }
    }
    let file_version = format!("{},{},{},0", nums[0], nums[1], nums[2]);

    println!("cargo:rerun-if-changed=app.rc");
      println!("cargo:rerun-if-changed=app.ico");
      println!("cargo:rerun-if-changed=app-tray.ico");
      println!("cargo:rerun-if-changed=app-light.ico");
    println!("cargo:rerun-if-changed=Cargo.toml");
    println!("cargo:rerun-if-env-changed=CARGO_PKG_VERSION");

    // 允许通过环境变量指定 windres；默认从 PATH 中查找（需安装 MinGW-w64）。
    let windres = env::var("WINDRES").unwrap_or_else(|_| "windres".to_string());

    let out_dir = PathBuf::from(env::var("OUT_DIR").unwrap());
    let generated_rc = out_dir.join("app_generated.rc");
    let obj = out_dir.join("app_res.o");

    // 生成带当前版本号的 .rc（图标路径保持相对 manifest 目录，windres 通过 --include-dir 找到）
    let template = fs::read_to_string(&rc).expect("读取 app.rc 失败");
    let generated = template
        .replace("@FILEVERSION@", &file_version)
        .replace("@VERSION@", &pkg_version);
    fs::write(&generated_rc, generated).expect("写 app_generated.rc 失败");

    let status = Command::new(&windres)
        .arg("--input")
        .arg(&generated_rc)
        .arg("--output")
        .arg(&obj)
        .arg("--output-format=coff")
        .arg("--codepage=65001") // .rc 是 UTF-8：不指定的话 windres 按 ANSI 读，中文会变乱码
        .arg("--include-dir")
        .arg(&manifest_dir)
        .current_dir(&manifest_dir)
        .status();

    match status {
        Ok(s) if s.success() => {
            println!("cargo:rustc-link-arg={}", obj.display());
        }
        Ok(s) => panic!("windres 失败（exit {:?}），路径: {}", s.code(), windres),
        Err(e) => panic!("无法执行 windres（{}）：{}", windres, e),
    }
}
