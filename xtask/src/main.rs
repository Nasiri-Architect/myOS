// xtask/src/main.rs
//! Host build, WASM app packager + Ed25519 signer, GPT builder, and QEMU launcher.

mod fat32;
mod gpt;
mod initramfs;
mod ovmf;

use std::env;
use std::fs::{self, File};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};

use cowfs_core::{BLOCK_SIZE, BlockDevice, CowFs, FsError};
use myos_abi::perm;
use pkg_format::{Manifest, PermRequest, build_signed_pkg, pubkey_from_seed};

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
    ("pci-bus", "myos-pci-bus"),
    ("virtio-blk", "myos-virtio-blk"),
    ("cowfs", "myos-cowfs"),
    ("display", "myos-display"),
    ("input", "myos-input"),
    ("compositor", "myos-compositor"),
    ("portal", "myos-portal"),
    ("wasm-host", "myos-wasm-host"),
    ("pkgmgr", "myos-pkgmgr"),
    ("os-panel", "myos-os-panel"),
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
    res_1080p: bool,
    virtio_input: bool,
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
    let mut res_1080p = false;
    let mut virtio_input = false;
    for arg in args {
        match arg.as_str() {
            "--release" => release = true,
            "--headless" => headless = true,
            "--gdb" => gdb = true,
            "--debug-int" => debug_int = true,
            "--1080p" => res_1080p = true,
            "--virtio-input" => virtio_input = true,
            other => return Err(format!("Unknown flag: {other}")),
        }
    }
    Ok(CliOptions {
        command,
        release,
        headless,
        gdb,
        debug_int,
        res_1080p,
        virtio_input,
    })
}

fn print_help() {
    println!("MyOS xtask helper");
    println!("  cargo xtask build [--release]");
    println!("  cargo xtask package [--release]");
    println!("  cargo xtask format-disk [--release]");
    println!("  cargo xtask run [--release] [--headless] [--1080p] [--virtio-input]");
    println!("  cargo xtask run-existing [--release] [--headless] [--1080p] [--virtio-input]");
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
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).parent().unwrap().to_path_buf()
}

fn run_checked(cmd: &mut Command, label: &str) -> Result<(), String> {
    let status = cmd.status().map_err(|e| format!("Failed spawning {label}: {e}"))?;
    if !status.success() {
        return Err(format!("{label} exited with status {status}"));
    }
    Ok(())
}

fn cargo_bin() -> String {
    env::var("CARGO").unwrap_or_else(|_| "cargo".to_string())
}

fn load_or_generate_user_seed(root: &Path) -> Result<[u8; 32], String> {
    let keys_dir = root.join("keys");
    let seed_path = keys_dir.join("user-ed25519.seed");
    if seed_path.is_file() {
        let bytes = fs::read(&seed_path).map_err(|e| format!("read seed: {e}"))?;
        if bytes.len() == 32 {
            return Ok(bytes.try_into().unwrap());
        }
    }
    fs::create_dir_all(&keys_dir).map_err(|e| format!("mkdir keys: {e}"))?;
    let mut seed = [0u8; 32];
    let mut urandom = File::open("/dev/urandom")
        .map_err(|e| format!("Failed opening /dev/urandom: {e}"))?;
    urandom
        .read_exact(&mut seed)
        .map_err(|e| format!("Failed reading 32 bytes from /dev/urandom: {e}"))?;
    fs::write(&seed_path, seed).map_err(|e| format!("write seed: {e}"))?;
    println!("[xtask] Generated local user Ed25519 keypair at {}", seed_path.display());
    Ok(seed)
}

fn build_and_sign_wasm_apps(root: &Path, seed: &[u8; 32]) -> Result<Vec<(&'static str, Vec<u8>)>, String> {
    let apps_dir = root.join("apps");
    let mut cmd = Command::new(cargo_bin());
    cmd.current_dir(&apps_dir)
        .args(["build", "--workspace", "--target", "wasm32-unknown-unknown", "--release"]);
    run_checked(&mut cmd, "cargo build WASM apps")?;

    let font_bytes = fs::read(root.join("assets/fonts/Vazirmatn-Regular.ttf"))
        .map_err(|e| format!("Missing assets/fonts/Vazirmatn-Regular.ttf: {e}"))?;
    let wasm_out = apps_dir.join("target/wasm32-unknown-unknown/release");

    let music_wasm = fs::read(wasm_out.join("music_mock.wasm")).map_err(|e| format!("read music_mock.wasm: {e}"))?;
    let editor_wasm = fs::read(wasm_out.join("text_editor.wasm")).map_err(|e| format!("read text_editor.wasm: {e}"))?;
    let rogue_wasm = fs::read(wasm_out.join("rogue_app.wasm")).map_err(|e| format!("read rogue_app.wasm: {e}"))?;

    let music_manifest = Manifest {
        id: "org.myos.music".to_string(),
        version: "0.1.0".to_string(),
        entry: "app_init".to_string(),
        quota_bytes: 32 * 1024,
        min_cols: 2, min_rows: 2, max_cols: 8, max_rows: 6, pref_cols: 2, pref_rows: 3,
        allow_fullscreen: false,
        permissions: vec![
            PermRequest { bit: perm::STORAGE, reason: "Save playlist and playback state".to_string() },
            PermRequest { bit: perm::TEXT, reason: "Render player UI labels".to_string() },
            PermRequest { bit: perm::TIME, reason: "Advance playback progress bar".to_string() },
            PermRequest { bit: perm::LOG, reason: "Write diagnostic log lines".to_string() },
        ],
    };
    let editor_manifest = Manifest {
        id: "org.myos.editor".to_string(),
        version: "0.1.0".to_string(),
        entry: "app_init".to_string(),
        quota_bytes: 64 * 1024,
        min_cols: 4, min_rows: 4, max_cols: 16, max_rows: 9, pref_cols: 6, pref_rows: 6,
        allow_fullscreen: true,
        permissions: vec![
            PermRequest { bit: perm::STORAGE, reason: "Save notes in isolated volume".to_string() },
            PermRequest { bit: perm::PORTAL, reason: "Export a document via user portal".to_string() },
            PermRequest { bit: perm::TEXT, reason: "Render Persian/English text".to_string() },
            PermRequest { bit: perm::INPUT, reason: "Receive typing while focused".to_string() },
            PermRequest { bit: perm::LOG, reason: "Write diagnostic log lines".to_string() },
        ],
    };
    let rogue_manifest = Manifest {
        id: "org.myos.rogue".to_string(),
        version: "0.1.0".to_string(),
        entry: "app_init".to_string(),
        quota_bytes: 16 * 1024,
        min_cols: 2, min_rows: 2, max_cols: 4, max_rows: 4, pref_cols: 2, pref_rows: 3,
        allow_fullscreen: false,
        permissions: vec![],
    };

    let music_pkg = build_signed_pkg(&music_manifest, &music_wasm, &font_bytes, seed)
        .map_err(|e| format!("sign music.pkg: {e:?}"))?;
    let editor_pkg = build_signed_pkg(&editor_manifest, &editor_wasm, &font_bytes, seed)
        .map_err(|e| format!("sign editor.pkg: {e:?}"))?;
    let rogue_pkg = build_signed_pkg(&rogue_manifest, &rogue_wasm, &[], seed)
        .map_err(|e| format!("sign rogue.pkg: {e:?}"))?;

    println!(
        "[xtask] Signed .pkg sizes: music={} B (wasm={} B), editor={} B (wasm={} B), rogue={} B (wasm={} B)",
        music_pkg.len(), music_wasm.len(), editor_pkg.len(), editor_wasm.len(), rogue_pkg.len(), rogue_wasm.len()
    );
    Ok(vec![
        ("music.pkg", music_pkg),
        ("editor.pkg", editor_pkg),
        ("rogue.pkg", rogue_pkg),
    ])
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
    let chosen = if stripped_ok && stripped_path.is_file() { stripped_path.as_path() } else { bin_path };
    fs::read(chosen).map_err(|e| format!("Failed reading {}: {e}", chosen.display()))
}

fn build_artifacts(root: &Path, release: bool) -> Result<(PathBuf, PathBuf, PathBuf), String> {
    let profile_dir = if release { "release" } else { "debug" };
    let seed = load_or_generate_user_seed(root)?;
    let pubkey = pubkey_from_seed(&seed).map_err(|e| format!("pubkey: {e:?}"))?;

    let mut boot_cmd = Command::new(cargo_bin());
    boot_cmd.current_dir(root).args(["build", "-p", "myos-boot", "--target", "x86_64-unknown-uefi"]);
    if release { boot_cmd.arg("--release"); }
    run_checked(&mut boot_cmd, "cargo build myos-boot")?;

    let mut kernel_cmd = Command::new(cargo_bin());
    kernel_cmd
        .current_dir(root)
        .env("RUSTFLAGS", KERNEL_RUSTFLAGS)
        .args(["build", "-p", "myos-kernel", "--target", "x86_64-unknown-none", "-Z", "build-std=core,alloc,compiler_builtins", "-Z", "build-std-features=compiler-builtins-mem"]);
    if release { kernel_cmd.arg("--release"); }
    run_checked(&mut kernel_cmd, "cargo build myos-kernel")?;

    let user_target_dir = root.join("target").join("user");
    let mut user_cmd = Command::new(cargo_bin());
    user_cmd
        .current_dir(root)
        .env("RUSTFLAGS", USER_RUSTFLAGS)
        .env("CARGO_TARGET_DIR", &user_target_dir)
        .args(["build", "--target", "x86_64-unknown-none", "-Z", "build-std=core,alloc,compiler_builtins", "-Z", "build-std-features=compiler-builtins-mem"]);
    for &(_, pkg) in USER_SERVICES {
        user_cmd.args(["-p", pkg]);
    }
    if release { user_cmd.arg("--release"); }
    run_checked(&mut user_cmd, "cargo build user services")?;

    let stage_dir = root.join("target").join("initramfs-stage");
    fs::create_dir_all(&stage_dir).map_err(|e| format!("mkdir stage: {e}"))?;

    let mut modules = Vec::new();
    for &(arch_name, pkg) in USER_SERVICES {
        let bin_path = user_target_dir.join("x86_64-unknown-none").join(profile_dir).join(pkg);
        let bytes = read_user_elf_slim(&bin_path, &stage_dir, arch_name)?;
        println!("[xtask] Service {arch_name}: {} bytes", bytes.len());
        modules.push((arch_name, bytes));
    }

    let pkgs = build_and_sign_wasm_apps(root, &seed)?;
    for p in pkgs {
        modules.push(p);
    }
    modules.push(("user.pub", pubkey.to_vec()));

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
    let mut dev = VecBlockDev { buf: vec![0u8; total_bytes] };
    let mut fs = Box::new(CowFs::empty());
    fs.format_in_place(&mut dev, total_blocks).map_err(|e| format!("cowfs format: {e:?}"))?;
    Ok(dev.buf)
}

fn image_path(root: &Path) -> PathBuf {
    root.join("dist").join(format!("{PRODUCT_NAME}-{VERSION}-UEFI-x86_64.img"))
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
    println!("[xtask] Assembled GPT disk: {} ({} bytes, initramfs={} bytes)", out.display(), gpt_disk.len(), initramfs_bytes.len());
    Ok(out)
}

fn run_qemu(root: &Path, disk_path: &Path, opts: &CliOptions) -> Result<(), String> {
    let fw = ovmf::locate_ovmf()?;
    let ovmf_vars_copy = root.join("target").join("OVMF_VARS.fd");
    fs::copy(&fw.vars_path, &ovmf_vars_copy).map_err(|e| format!("copy OVMF_VARS: {e}"))?;
    let mut cmd = Command::new("qemu-system-x86_64");
    cmd.args(["-machine", "q35", "-m", "768M", "-smp", "1"]);
    cmd.arg("-drive").arg(format!("if=pflash,format=raw,readonly=on,file={}", fw.code_path.display()));
    cmd.arg("-drive").arg(format!("if=pflash,format=raw,file={}", ovmf_vars_copy.display()));
    cmd.arg("-drive").arg(format!("if=none,id=osdisk,format=raw,file={}", disk_path.display()));
    cmd.args(["-device", "virtio-blk-pci,drive=osdisk,disable-legacy=on,disable-modern=off"]);
    if opts.res_1080p {
        cmd.args(["-vga", "none", "-device", "bochs-display,xres=1920,yres=1080"]);
    }
    if opts.virtio_input {
        cmd.args(["-device", "virtio-keyboard-pci,disable-legacy=on,disable-modern=off"]);
    }
    cmd.args(["-serial", "stdio"]);
    if opts.headless { cmd.args(["-display", "none"]); }
    if opts.gdb { cmd.args(["-s", "-S"]); }
    if opts.debug_int { cmd.args(["-d", "int,cpu_reset", "-no-reboot"]); }
    println!("[xtask] Launching QEMU (q35 + OVMF + 768M RAM)");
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
        Subcommand::Build => Ok(()),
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
