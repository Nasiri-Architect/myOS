// userlib/src/arch/mod.rs
//! Architecture HAL seam for user-space syscall entry and monotonic counter access.

#[cfg(target_arch = "x86_64")]
pub mod x86_64;
#[cfg(target_arch = "x86_64")]
pub use self::x86_64 as target;

#[cfg(target_arch = "aarch64")]
compile_error!("AArch64 userlib backend is not implemented yet.");
