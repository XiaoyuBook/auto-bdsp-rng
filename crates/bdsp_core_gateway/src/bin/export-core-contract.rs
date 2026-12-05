use std::{env, error::Error, fs, path::PathBuf};

fn main() -> Result<(), Box<dyn Error>> {
    let mut args = env::args_os().skip(1);
    let destination = args.next().map(PathBuf::from).unwrap_or_else(|| {
        PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../frontend/src/contract/generated/core-contract.ts")
    });
    if args.next().is_some() {
        return Err("用法: export-core-contract [输出文件路径]".into());
    }
    let typescript = bdsp_core_gateway::export_typescript()?;
    if let Some(parent) = destination.parent().filter(|p| !p.as_os_str().is_empty()) {
        fs::create_dir_all(parent)?;
    }
    fs::write(&destination, typescript)?;
    println!("{}", destination.display());
    Ok(())
}
