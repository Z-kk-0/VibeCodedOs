//! The first program – the only one the kernel starts (DECISIONS.md, 021).
//!
//! It decides what runs and who may talk to whom: it makes the endpoints,
//! mints a badged sending end per program (so the log knows who's
//! talking), starts every program with exactly the handles it needs, and
//! finally checks how the test programs ended. It exits 0 only if all of
//! them ended as they must – the kernel's boot check looks at nothing else.
//!
//! `shout` starts last on purpose: `owner` and `giver` look it up in the
//! directory before it exists, and the directory makes them wait.
//!
//! The screen goes to `display` and nobody else (DECISIONS.md, 023): init
//! moves the device handle away without ever opening it. `paint` draws
//! through `display`.
//!
//! The keyboard (DECISIONS.md, 025) works the same way: its interrupt and
//! ports go to `keyboard` alone, which calls `terminal` with every key –
//! through the terminal's endpoint. The terminal starts only after paint is
//! done, so its strip lands on top of the picture.
//!
//! The shell (DECISIONS.md, 026) reads its commands from the terminal. It
//! gets two directories (028): `/bin`, read-only – what it may start – and
//! `/home`, to read and write. The rest of the disk doesn't exist for it.
//!
//! Only the boot chain is built into the kernel (DECISIONS.md, 028): log,
//! ramdisk and fs. Init starts those first, then loads every other program
//! from the disk – `/system` for services and checks, `/bin` for the rest.
//!
//! Handles: 0 = console, 1–3 = the programs log, ramdisk, fs; 4 = the
//! screen, 5 = the disk (devices); 6, 7 = the keyboard's ports and
//! interrupt.

#![no_std]
#![no_main]

use userlib::files::{self, Directory, RIGHT_READ, RIGHTS_ALL, load_program};
use userlib::set_log;
use userlib::{Ended, Error, Handle, Memory, Pass, abi, endpoint_new, exit, mint, println};
use userlib::{spawn, wait};

const CONSOLE: Handle = Handle(0);
const LOG: Handle = Handle(1);
const RAMDISK: Handle = Handle(2);
const FS: Handle = Handle(3);
const SCREEN: Handle = Handle(4);
const DISK: Handle = Handle(5);
const KEYBOARD_PORTS: Handle = Handle(6);
const KEYBOARD_INTERRUPT: Handle = Handle(7);
/// The CPU exception the attackers must be stopped by.
const PAGE_FAULT: u64 = 14;
/// Handed to hello at its start, in a page of its own.
const GREETING: &str = "a page from init, handed over at your start";

#[unsafe(no_mangle)]
extern "C" fn _start() -> ! {
    // Endpoints first; every sending end is minted before its receiving
    // end moves away to its service.
    let log = must(endpoint_new(), 1);
    let log_for = |name| must(mint(log, abi::badge_from_name(name)), 2);
    let directory = must(endpoint_new(), 3);
    let directory_for = |name| must(mint(directory, abi::badge_from_name(name)), 4);
    let vandal = must(endpoint_new(), 5);
    let vandal_for_owner = must(mint(vandal, abi::badge_from_name("owner")), 6);
    let terminal = must(endpoint_new(), 18);
    let terminal_for = |name| must(mint(terminal, abi::badge_from_name(name)), 19);
    let terminal_for_keyboard = terminal_for("keyboard");
    let terminal_for_shell = terminal_for("shell");

    let disk = must(endpoint_new(), 24);
    let disk_for_fs = must(mint(disk, abi::badge_from_name("fs")), 25);
    let files = must(endpoint_new(), 26);
    // The whole disk, to read and write: ours alone, it ends with us.
    let root = Directory(must(mint(files, files::badge(files::ROOT, RIGHTS_ALL)), 27));

    let my_log = log_for("init");
    let [
        log_ramdisk,
        log_fs,
        log_dir,
        log_shout,
        log_vandal,
        log_hello,
        log_owner,
        log_giver,
        log_intruder,
        log_display,
        log_paint,
        log_keyboard,
        log_terminal,
    ] = [
        "ramdisk", "fs", "dir", "shout", "vandal", "hello", "owner", "giver", "intruder",
        "display", "paint", "keyboard", "terminal",
    ]
    .map(log_for);
    let [
        directory_shout,
        directory_owner,
        directory_giver,
        directory_display,
        directory_paint,
        directory_terminal,
        directory_shell,
    ] = [
        "shout", "owner", "giver", "display", "paint", "terminal", "shell",
    ]
    .map(directory_for);

    must(spawn(LOG, [Pass::Move(log), Pass::Move(CONSOLE)]), 7);
    set_log(my_log);
    println!(
        "Started the log; now the disk, then the others - each with only the handles it needs."
    );
    must(
        spawn(
            RAMDISK,
            [Pass::Move(log_ramdisk), Pass::Move(disk), Pass::Move(DISK)],
        ),
        28,
    );
    must(
        spawn(
            FS,
            [
                Pass::Move(log_fs),
                Pass::Move(files),
                Pass::Move(disk_for_fs),
            ],
        ),
        29,
    );
    let system = must(root.open_directory("system", RIGHT_READ), 30);
    let bin = must(root.open_directory("bin", RIGHT_READ), 31);
    let [
        dir_program,
        shout_program,
        vandal_program,
        owner_program,
        display_program,
        keyboard_program,
        terminal_program,
        shell_program,
    ] = [
        "dir", "shout", "vandal", "owner", "display", "keyboard", "terminal", "shell",
    ]
    .map(|name| must(load_program(&system, name), 32));
    let [
        hello_program,
        giver_program,
        intruder_program,
        paint_program,
    ] = ["hello", "giver", "intruder", "paint"].map(|name| must(load_program(&bin, name), 33));
    println!("Loaded 12 programs from the disk.");

    must(
        spawn(dir_program, [Pass::Move(log_dir), Pass::Move(directory)]),
        8,
    );
    let vandal = must(
        spawn(vandal_program, [Pass::Move(log_vandal), Pass::Move(vandal)]),
        9,
    );
    let mut greeting = must(Memory::new(1), 15);
    greeting.bytes_mut()[..GREETING.len()].copy_from_slice(GREETING.as_bytes());
    let hello = must(
        spawn(
            hello_program,
            [Pass::Move(log_hello), Pass::Memory(greeting)],
        ),
        10,
    );
    let owner = must(
        spawn(
            owner_program,
            [
                Pass::Move(log_owner),
                Pass::Move(directory_owner),
                Pass::Move(vandal_for_owner),
            ],
        ),
        11,
    );
    let giver = must(
        spawn(
            giver_program,
            [Pass::Move(log_giver), Pass::Move(directory_giver)],
        ),
        12,
    );
    must(
        spawn(
            shout_program,
            [Pass::Move(log_shout), Pass::Move(directory_shout)],
        ),
        13,
    );
    let intruder = must(spawn(intruder_program, [Pass::Move(log_intruder)]), 14);
    must(
        spawn(
            display_program,
            [
                Pass::Move(log_display),
                Pass::Move(directory_display),
                Pass::Move(SCREEN),
            ],
        ),
        16,
    );
    let paint = must(
        spawn(
            paint_program,
            [Pass::Move(log_paint), Pass::Move(directory_paint)],
        ),
        17,
    );

    let expected = [
        ("hello", hello, Ended::Exited(0)),
        ("owner", owner, Ended::Exited(0)),
        ("vandal", vandal, Ended::Killed(PAGE_FAULT)),
        ("giver", giver, Ended::Killed(PAGE_FAULT)),
        ("intruder", intruder, Ended::Killed(PAGE_FAULT)),
        ("paint", paint, Ended::Exited(0)),
    ];
    let programs = expected.len();
    let mut failures = 0;
    for (name, child, must_end) in expected {
        let ended = wait(child);
        if ended != Ok(must_end) {
            println!("{name} ended as {ended:?}, but should have: {must_end:?}");
            failures += 1;
        }
    }
    // The picture is on the screen: now the terminal, keyboard and shell.
    must(
        spawn(
            terminal_program,
            [
                Pass::Move(log_terminal),
                Pass::Move(directory_terminal),
                Pass::Move(terminal),
            ],
        ),
        20,
    );
    must(
        spawn(
            keyboard_program,
            [
                Pass::Move(log_keyboard),
                Pass::Move(KEYBOARD_PORTS),
                Pass::Move(KEYBOARD_INTERRUPT),
                Pass::Move(terminal_for_keyboard),
            ],
        ),
        21,
    );
    // The shell may start what is in /bin and work in /home – nothing else.
    let shell_bin = must(root.open_directory("bin", RIGHT_READ), 22);
    let home = must(root.open_directory("home", RIGHTS_ALL), 23);
    must(
        spawn(
            shell_program,
            [
                Pass::Move(terminal_for_shell),
                Pass::Move(directory_shell),
                Pass::Move(shell_bin.into_handle()),
                Pass::Move(home.into_handle()),
            ],
        ),
        34,
    );
    if failures == 0 {
        println!("All {programs} programs ended as they should. The services keep running.");
    }
    exit(failures)
}

/// The value, or exit with `code`: init can't go on without it.
fn must<T>(result: Result<T, Error>, code: u64) -> T {
    match result {
        Ok(value) => value,
        Err(error) => {
            println!("setup step {code} failed: {error:?}");
            exit(100 + code)
        }
    }
}
