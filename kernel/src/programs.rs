//! The boot chain: the programs built into the kernel image (DECISIONS.md,
//! 028). Everything else comes from the disk – but something has to read
//! the disk first: `ramdisk` serves its blocks, `fs` the files on it, `log`
//! lets them all speak, `init` starts them.
//! `cargo xtask build` compiles them first and points `HEMATITE_PROGRAMS`
//! at the folder with the results (default: .cargo/config.toml).

macro_rules! program {
    ($name:ident, $file:literal) => {
        pub static $name: &[u8] = include_bytes!(concat!(env!("HEMATITE_PROGRAMS"), "/", $file));
    };
}

program!(INIT, "init");
program!(LOG, "log");
program!(RAMDISK, "ramdisk");
program!(FS, "fs");
