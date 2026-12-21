// xtask/src/main.rs
//! Host build, initramfs packer, dual-partition GPT builder, and QEMU launcher.

mod fat32;
mod gpt;
mod initramfs;
mod ovmf;

use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};

use cowfs_core::{BLOCK_SIZE, BlockDevice, CowFs, FsError};

const PRODUCT_NAME: &str = "MyOS";
const VERSION: &str = env!("CARGO_PKG_VERSION");
const ESP_SIZE_MIB: u64 = 38;
const COWFS_SIZE_MIB: u64 = 16;

const KERNEL_RUSTFLAGS: &str =
    "-C relocation-model=static -C code-model=kernel -C link-arg=-z -C link-arg=max-page-size=0x1000 -C force-frame-pointers=yes";
const USER_RUSTFLAGS: &str =
    "-C relocation-model=static -C link-arg=-z -C link-arg=max-page-size=0x1000 -C force-frame-pointers=yes";

const USER_SERVICES: &[(&str, &str)] = &[
    ("init", "myos-init"),
    ("server", "myos-server"),
    ("client", "myos-client"),
    ("rogue", "myos-rogue"),
    ("crasher", "myos-crasher"),
    ("pci-bus", "myos-pci-bus"),
    ("virtio-blk", "myos-virtio-blk"),
    ("cowfs", "myos-cowfs"),
    ("fs-test", "myos-fs-test"),
];

struct VecBlockDev {
    buf: Vec<u8>,
}

impl BlockDevice for VecBlockDev {
    fn read_block(&mut self, block_id: u64, out: &mut [u8; BLOCK_SIZE]) -> Result<(), FsError> {
        let off = (block_id as usize) * BLOCK_SIZE;
        let slice = self.buf.get(off..off + BLOCK_SIZE).ok_or(FsError::Io)?;
        out.copy_from_slice(slice);
        Ok(())
    }

    fn write_block(&mut self, block_id: u64, src: &[u8; BLOCK_SIZE]) -> Result<(), FsError> {
        let off = (block_id as usize) * BLOCK_SIZE;
        let slice = self.buf.get_mut(off..off + BLOCK_SIZE).ok_or(FsError::Io)?;
        slice.copy_from_slice(src);
        Ok(())
    }

    fn flush(&mut self) -> Result<(), FsError> {
        Ok(())
    }
}

struct CliOptions {
    command: Subcommand,
    release: bool,
    headless: bool,
    gdb: bool,
    debug_int: bool,
}

enum Subcommand {
    Build,
    Package,
    FormatDisk,
    Run,
    RunExisting,
    Help,
}

fn parse_args() -> Result<CliOptions, String> {
    let mut args = env::args().skip(1);
    let cmd_str = args.next().unwrap_or_else(|| "help".to_string());
    let command = match cmd_str.as_str() {
        "build" => Subcommand::Build,
        "package" => Subcommand::Package,
        "format-disk" => Subcommand::FormatDisk,
        "run" => Subcommand::Run,
        "run-existing" => Subcommand::RunExisting,
        "help" | "-h" | "--help" => Subcommand::Help,
        other => return Err(format!("Unknown subcommand: {other}")),
    };

    let mut release = false;
    let mut headless = false;
    let mut gdb = false;
    let mut debug_int = false;
    for arg in args {
        match arg.as_str() {
            "--release" => release = true,
            "--headless" => headless = true,
            "--gdb" => gdb = true,
            "--debug-int" => debug_int = true,
            other => return Err(format!("Unknown flag: {other}")),
        }
    }
    Ok(CliOptions {
        command,
        release,
        headless,
        gdb,
        debug_int,
    })
}

fn print_help() {
    println!("MyOS xtask helper");
    println!("Usage:");
    println!("  cargo xtask build [--release]");
    println!("  cargo xtask package [--release]");
    println!("  cargo xtask format-disk [--release]");
    println!("  cargo xtask run [--release] [--headless] [--gdb] [--debug-int]");
    println!("  cargo xtask run-existing [--release] [--headless] [--gdb] [--debug-int]");
}

fn workspace_root() -> PathBuf {
    if let Ok(mut dir) = env::current_dir() {
        loop {
            let candidate = dir.join("Cargo.toml");
            if candidate.is_file()
                && fs::read_to_string(&candidate)
                    .map(|text| text.contains("[workspace]"))
                    .unwrap_or(false)
            {
                return dir;
            }
            if !dir.pop() {
                break;
            }
        }
    }
    let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    manifest_dir.parent().unwrap().to_path_buf()
}

fn run_checked(cmd: &mut Command, label: &str) -> Result<(), String> {
    let status = cmd.status().map_err(|e| format!("Failed to spawn {label}: {e}"))?;
    if !status.success() {
        return Err(format!("{label} exited with status {status}"));
    }
    Ok(())
}

fn cargo_bin() -> String {
    env::var("CARGO").unwrap_or_else(|_| "cargo".to_string())
}

fn read_user_elf_slim(bin_path: &Path, stage_dir: &Path, name: &str) -> Result<Vec<u8>, String> {
    let stripped_path = stage_dir.join(format!("{name}.elf"));
    let stripped_ok = Command::new("strip")
        .args(["--strip-debug", "-o"])
        .arg(&stripped_path)
        .arg(bin_path)
        .status()
        .map(|s| s.success())
        .unwrap_or(false);
    let chosen = if stripped_ok && stripped_path.is_file() {
        stripped_path.as_path()
    } else {
        bin_path
    };
    fs::read(chosen).map_err(|e| format!("Failed reading {}: {e}", chosen.display()))
}

fn build_artifacts(root: &Path, release: bool) -> Result<(PathBuf, PathBuf, PathBuf), String> {
    let profile_dir = if release { "release" } else { "debug" };

    let mut boot_cmd = Command::new(cargo_bin());
    boot_cmd
        .current_dir(root)
        .args(["build", "-p", "myos-boot", "--target", "x86_64-unknown-uefi"]);
    if release {
        boot_cmd.arg("--release");
    }
    run_checked(&mut boot_cmd, "cargo build myos-boot")?;

    let mut kernel_cmd = Command::new(cargo_bin());
    kernel_cmd
        .current_dir(root)
        .env("RUSTFLAGS", KERNEL_RUSTFLAGS)
        .args([
            "build",
            "-p",
            "myos-kernel",
            "--target",
            "x86_64-unknown-none",
            "-Z",
            "build-std=core,alloc,compiler_builtins",
            "-Z",
            "build-std-features=compiler-builtins-mem",
        ]);
    if release {
        kernel_cmd.arg("--release");
    }
    run_checked(&mut kernel_cmd, "cargo build myos-kernel")?;

    let user_target_dir = root.join("target").join("user");
    let mut user_cmd = Command::new(cargo_bin());
    user_cmd
        .current_dir(root)
        .env("RUSTFLAGS", USER_RUSTFLAGS)
        .env("CARGO_TARGET_DIR", &user_target_dir)
        .args([
            "build",
            "--target",
            "x86_64-unknown-none",
            "-Z",
            "build-std=core,compiler_builtins",
            "-Z",
            "build-std-features=compiler-builtins-mem",
        ]);
    for &(_, pkg) in USER_SERVICES {
        user_cmd.args(["-p", pkg]);
    }
    if release {
        user_cmd.arg("--release");
    }
    run_checked(&mut user_cmd, "cargo build user services")?;

    let stage_dir = root.join("target").join("initramfs-stage");
    fs::create_dir_all(&stage_dir).map_err(|e| format!("mkdir stage: {e}"))?;

    let mut modules = Vec::with_capacity(USER_SERVICES.len());
    for &(arch_name, pkg) in USER_SERVICES {
        let bin_path = user_target_dir
            .join("x86_64-unknown-none")
            .join(profile_dir)
            .join(pkg);
        let bytes = read_user_elf_slim(&bin_path, &stage_dir, arch_name)?;
        modules.push((arch_name, bytes));
    }

    let archive = initramfs::build_initramfs(&modules)?;
    let initramfs_path = root.join("target").join("initramfs.img");
    fs::write(&initramfs_path, &archive).map_err(|e| format!("write initramfs: {e}"))?;

    let target_dir = root.join("target");
    Ok((
        target_dir.join("x86_64-unknown-uefi").join(profile_dir).join("myos-boot.efi"),
        target_dir.join("x86_64-unknown-none").join(profile_dir).join("myos-kernel"),
        initramfs_path,
    ))
}

fn build_fresh_cowfs_image() -> Result<Vec<u8>, String> {
    let total_bytes = (COWFS_SIZE_MIB as usize) * 1024 * 1024;
    let total_blocks = (total_bytes / BLOCK_SIZE) as u64;
    let mut dev = VecBlockDev {
        buf: vec![0u8; total_bytes],
    };
    let mut fs = Box::new(CowFs::empty());
    fs.format_in_place(&mut dev, total_blocks)
        .map_err(|e| format!("cowfs format failed: {e:?}"))?;
    Ok(dev.buf)
}

fn image_path(root: &Path) -> PathBuf {
    root.join("dist")
        .join(format!("{PRODUCT_NAME}-{VERSION}-UEFI-x86_64.img"))
}

fn assemble_disk(root: &Path, boot_efi: &Path, kernel_elf: &Path, initramfs_img: &Path) -> Result<PathBuf, String> {
    let boot_bytes = fs::read(boot_efi).map_err(|e| format!("read boot efi: {e}"))?;
    let kernel_bytes = fs::read(kernel_elf).map_err(|e| format!("read kernel elf: {e}"))?;
    let initramfs_bytes = fs::read(initramfs_img).map_err(|e| format!("read initramfs: {e}"))?;

    let fat_image = fat32::build_esp_fat32(ESP_SIZE_MIB, &boot_bytes, &kernel_bytes, &initramfs_bytes)?;
    let cowfs_image = build_fresh_cowfs_image()?;
    let gpt_disk = gpt::wrap_esp_and_cowfs_in_gpt(&fat_image, &cowfs_image)?;

    let dist_dir = root.join("dist");
    fs::create_dir_all(&dist_dir).map_err(|e| format!("mkdir dist: {e}"))?;
    let out = image_path(root);
    fs::write(&out, &gpt_disk).map_err(|e| format!("write disk: {e}"))?;

    println!(
        "[xtask] Assembled GPT disk (ESP {} MiB + cowfs {} MiB): {} ({} bytes, initramfs={} bytes)",
        ESP_SIZE_MIB,
        COWFS_SIZE_MIB,
        out.display(),
        gpt_disk.len(),
        initramfs_bytes.len()
    );
    Ok(out)
}

fn run_qemu(root: &Path, disk_path: &Path, opts: &CliOptions) -> Result<(), String> {
    let fw = ovmf::locate_ovmf()?;
    let ovmf_vars_copy = root.join("target").join("OVMF_VARS.fd");
    fs::copy(&fw.vars_path, &ovmf_vars_copy).map_err(|e| format!("copy OVMF_VARS: {e}"))?;

    let mut cmd = Command::new("qemu-system-x86_64");
    cmd.args(["-machine", "q35", "-m", "256M", "-smp", "1"]);
    cmd.arg("-drive").arg(format!("if=pflash,format=raw,readonly=on,file={}", fw.code_path.display()));
    cmd.arg("-drive").arg(format!("if=pflash,format=raw,file={}", ovmf_vars_copy.display()));
    // Pure modern virtio 1.x PCI block device (legacy/transitional disabled).
    cmd.arg("-drive").arg(format!("if=none,id=osdisk,format=raw,file={}", disk_path.display()));
    cmd.args(["-device", "virtio-blk-pci,drive=osdisk,disable-legacy=on,disable-modern=off"]);
    cmd.args(["-serial", "stdio"]);

    if opts.headless {
        cmd.args(["-display", "none"]);
    }
    if opts.gdb {
        cmd.args(["-s", "-S"]);
    }
    if opts.debug_int {
        cmd.args(["-d", "int,cpu_reset", "-no-reboot"]);
    }

    println!("[xtask] Launching QEMU (q35 + OVMF + modern virtio-blk-pci)");
    run_checked(&mut cmd, "qemu-system-x86_64")
}

fn run() -> Result<(), String> {
    let opts = parse_args()?;
    if matches!(opts.command, Subcommand::Help) {
        print_help();
        return Ok(());
    }
    let root = workspace_root();

    if matches!(opts.command, Subcommand::RunExisting) {
        let disk = image_path(&root);
        if !disk.is_file() {
            return Err(format!("Existing disk image not found: {}", disk.display()));
        }
        return run_qemu(&root, &disk, &opts);
    }

    let (boot_efi, kernel_elf, initramfs_img) = build_artifacts(&root, opts.release)?;
    match opts.command {
        Subcommand::Build => {
            println!("[xtask] Built boot, kernel, and initramfs");
            Ok(())
        }
        Subcommand::Package | Subcommand::FormatDisk => {
            let _ = assemble_disk(&root, &boot_efi, &kernel_elf, &initramfs_img)?;
            Ok(())
        }
        Subcommand::Run => {
            let disk = assemble_disk(&root, &boot_efi, &kernel_elf, &initramfs_img)?;
            run_qemu(&root, &disk, &opts)
        }
        Subcommand::RunExisting | Subcommand::Help => Ok(()),
    }
}

fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(msg) => {
            eprintln!("[xtask ERROR] {msg}");
            ExitCode::FAILURE
        }
    }
}
