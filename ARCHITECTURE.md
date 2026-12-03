# Hematite – Architecture

How Hematite works today, where the code lives, and what comes next.
*Why* things are the way they are: [DECISIONS.md](DECISIONS.md).

## Where we're heading

An **ownership microkernel** (DECISIONS 012): the kernel only manages memory, switches tasks and
delivers messages. Drivers and services run as isolated user-space programs. Resources are
capabilities, and passing them between processes follows Rust's rules – *move*, *shared borrow*,
*exclusive borrow* – enforced by the page tables.

## Boot flow (what happens today)

```
UEFI firmware (OVMF in QEMU)
  └─ loads \EFI\BOOT\BOOTX64.EFI = our loader, calls efi_main          loader/src/main.rs
       ├─ copies the embedded kernel ELF into firmware memory,
       │  relocates it for 0xFFFF_FFFF_8000_0000 (static PIE)            loader/src/kernel_image.rs, elf/
       ├─ finds the ACPI root pointer, reserves 2 pages below 1 MiB
       │  where the other cores will start                               loader/src/main.rs
       ├─ finds the screen: GOP's current mode → framebuffer             loader/src/screen.rs
       ├─ finds the disk: the first Block I/O device holding Strata,
       │  read whole into memory (the ramdisk)                           loader/src/disk.rs
       ├─ allocates the handoff buffers, peeks at the memory map         loader/src/handoff.rs
       ├─ builds page tables: kernel (W^X), physical memory window       loader/src/address_space.rs,
       │  (2 MiB without RAM: uncached; framebuffer left out),           loader/src/window.rs, paging/
       │  temporary identity map
       ├─ final memory map → ExitBootServices → BootInfo
       └─ enables NX + write protection, loads CR3, jumps to _start
            kernel _start: cli, own stack                                kernel/src/arch/start.rs
            kernel_main:                                                 kernel/src/main.rs
              ├─ serial port COM1 (all output)                           kernel/src/serial.rs
              ├─ own GDT + TSS (in the boot core's PerCore), IDT,
              │  legacy PIC masked, page attribute table (+ WC)          kernel/src/arch/
              ├─ int3 round trip (tests the interrupt path)
              ├─ APIC timer calibrated with the PIT, 100 Hz, sti         kernel/src/arch/apic.rs
              ├─ waits 10 ticks
              ├─ memory::start                                           kernel/src/memory/
              │    ├─ frame table: every RAM frame + its state           frame_table/
              │    ├─ removes the identity map (frees its tables), unmaps
              │    │  the boot stack's guard page → lower half empty
              │    ├─ reclaims firmware + loader memory
              │    └─ self-checks: frames, heap (Vec, Box, String, BTreeMap)  memory/checks.rs
              ├─ task::init: boot code becomes task 0, idle task created  kernel/src/task/
              ├─ start_other_cores: ACPI MADT → APIC IDs; for each core   kernel/src/arch/smp/, acpi/
              │    INIT, STARTUP ×2 → startup code: real mode → long mode
              │    → ap_entry: kernel page tables, PAT, own GDT/TSS, IDT
              │    → other_core_main: joins scheduler, timer on, idles   kernel/src/main.rs
              ├─ "N cores online."          ← the boot test checks N
              ├─ task::check: 4 busy tasks + 1 sleeper must interleave,
              │  on more than one core; a faulting and a panicking task
              │  must end alone (contained kernel bugs); freeing their
              │  stacks must have sent TLB shootdowns                     task/checks.rs
              ├─ device interrupts: ACPI MADT → I/O APICs, every line     kernel/src/arch/io_apic.rs
              │  masked; only IRQ 1 (keyboard) routed, to core 1
              ├─ ipc::check: starts only `init` (console, 3 Program        kernel/src/ipc/checks.rs
              │  handles: log, ramdisk, fs; the screen and the disk as
              │  Devices, the keyboard's ports and interrupt), waits for it  programs/init
              │    init: endpoints, badged sending ends, starts log,
              │    ramdisk (gets the disk) and fs (mounts Strata on it);
              │    loads every other program from /system and /bin;
              │    starts dir, vandal, hello, owner, giver, shout, intruder,
              │    display (gets the screen), paint (draws through it);
              │    checks how each test program ended; then terminal,
              │    keyboard (gets the keyboard's handles) and shell (gets
              │    /bin read-only and /home) → exit 0 / n
              │  afterwards: log, ramdisk, fs, dir, shout, display,
              │  keyboard, terminal and shell keep running
              ├─ "Hematite kernel ready."   ← the boot test looks for this line
              └─ the boot task ends: from now on only idle tasks (hlt) run
                 in the kernel, everything else is user programs
```

Physical memory the loader reserves for starting cores (`MemoryKind::CoreStartup`, never freed):
page 1 = the startup code (`kernel/src/arch/smp/startup_code.rs`, copied there), page 2 = the root
of the page tables cores start on.

Address space (upper half = kernel, shared by all; lower half = one per user program):

| Start | What | Defined in |
|---|---|---|
| `0xFFFF_FFFF_8000_0000` | kernel image (W^X) | `boot_info` |
| `0xFFFF_FF00_0000_0000` | kernel heap, 448 GiB, grows on demand | `kernel/src/memory/allocator.rs` |
| `0xFFFF_FF70_0000_0000` | kernel stacks, 64 KiB slots with guard pages | `kernel/src/memory/stacks.rs` |
| `0xFFFF_8000_0000_0000` | physical memory window (`memory::physical_to_pointer`); RAM write-back, the rest uncached, the framebuffer left out | `boot_info` |
| `0x0000_7FFF_FFFF_0000` | top of a program's stack (grows on demand up to 8 MiB; guard pages above and below) | `kernel/src/task/program.rs` |
| `0x0000_1000_0000_0000` | a program's memory objects, owned or borrowed (guard page after each) | `kernel/src/ipc/process.rs` |
| `0x0000_0000_0040_0000` | a program's image (W^X, user) | `kernel/src/task/program.rs` |

All interrupts enter through one path: a 16-byte stub per vector → `interrupt_common` saves all
registers into an `InterruptFrame` → `interrupt_dispatch` in Rust (DECISIONS 008). The dispatcher
returns the frame to resume; on a timer tick, `int 0x30` (kernel sleep/exit) or `int 0x80` (system
call) that may be another task's frame on another stack – that is the whole task switch
(DECISIONS 017). Switching to a user program also loads its CR3 and puts its kernel stack into the
TSS, where the CPU finds it on the next interrupt from ring 3 (DECISIONS 018).

Multi-core (DECISIONS 019): every core runs the same path. A core finds its own data
(`arch/per_core.rs`: GDT, TSS, index, APIC ID) with `sgdt`, because its GDT is the first field of
its `PerCore`. All cores share one run queue (one lock), each with its own current and idle task.
Besides the frame, the dispatcher returns the previous task's `leaving` flag; the stub clears it
once it switched stacks, and only then may another core run or free that task. Changing a mapping
sends a TLB shootdown (`arch/shootdown.rs`) to the cores that have that address space loaded.

| Vector | What |
|---|---|
| `0x00`–`0x1F` | CPU exceptions (`0x02` NMI doubles as "stop" after a kernel panic elsewhere) |
| `0x20` | APIC timer (every core; only core 0 advances the clock) |
| `0x30` | yield (`int 0x30`, kernel tasks) |
| `0x40` | TLB shootdown IPI |
| `0x50`–`0x5F` | ISA device interrupts through the I/O APIC, spread over the cores (today only `0x51`, the keyboard) |
| `0x80` | system call (`int 0x80`, callable from ring 3) |
| `0xFF` | APIC spurious interrupt |

System calls (`abi` crate, register table there): `int 0x80`, number in `rax`. `exit`, `sleep`,
and the capability calls (DECISIONS 020, 021, 027): `call`, `send`, `receive`, `reply`, `memory_new`,
`drop`, `endpoint_new`, `mint`, `revoke`. Kernel objects answer `call` at once: the console prints, a
`Program` starts a process, a `Child` says how it ended (or is stopped by its parent), a `Device` opens (its handle becomes the
device's memory, mapped into the caller), `Ports` reads or writes an I/O port. An `Interrupt` answers
when its device line fires.
Programs use `userlib` (typed wrappers, `println!` via the `log` service, panic handler).

Capabilities and IPC (`kernel/src/ipc/`, DECISIONS 020, 021, 027): each process (`ipc/process.rs`) has
an address space, a handle table and what it waits for. A message is four words plus at most one
handle, moved between the tasks' saved frames under the scheduler lock; every received message
comes with a one-shot reply handle. Memory objects change hands by the rules in `ipc/transfer.rs`:
move (sender loses the mapping), lend `&` (read-only for both), lend `&mut` (lender loses the
mapping) – a borrow ends with its reply handle. Endpoints (`ipc/endpoint.rs`) close when their
last receiving end is gone and keep a generation per badge for `revoke`; queue waits can time out
(`ipc/timeouts.rs`). The kernel starts only `init`, which wires everything else up.

Waiting for several things at once (DECISIONS 027): `send` is a `call` that doesn't wait. The answer
– the reply, or why there is none – is queued as a message on the sender's *mailbox*, an endpoint
it receives on, tagged with a number it chose; children (their end) and interrupt lines (their
next interrupt) answer the same way. So one `receive` waits for everything (`userlib::Mailbox`).
A call is now either blocked (`Caller` without mailbox, result into its frame) or on its way
(`Caller` with mailbox); what a `send` attaches travels with it (`transfer::Carried`). A borrow
keeps lent memory alive by itself (`Arc<Memory>` in `Lend`), so a lender may end – stopped, even
while waiting for its reply – without pulling frames out from under the borrower.

Devices and caching (DECISIONS 023): a memory object is RAM or *device memory* (`ipc/memory.rs`)
– same ownership rules, never zeroed or freed, and every mapping of it uses the device's caching
(`paging::Caching` in the page table's PWT/PCD bits; entry 1 of the page attribute table is
write-combining, `x86::pat`). The screen's framebuffer is such an object, behind a `Device`
handle that `init` moves to `display`. Clients lend `display` their pixels (`userlib::display`).

Device interrupts (DECISIONS 025): the I/O APIC (`arch/io_apic.rs`, wiring from the ACPI MADT) keeps
every line masked except the ones handed out. When a routed line fires, the kernel acknowledges it
and wakes the program waiting in `call` on its `Interrupt` handle (`ipc/interrupt.rs`) – the
interrupt *is* the reply – or posts the answer to the mailbox it named with `send`. Port I/O goes through a `Ports` handle (`ipc/ports.rs`): the kernel does
the `in`/`out` for the ports asked for, up to four per call. `keyboard` holds both for the keyboard controller and
calls `terminal` with each key (`userlib::keyboard`).

Files (DECISIONS 028): the loader reads the disk image (`build/disk.img`, made by `xtask` with the
`strata` crate) into memory; the kernel hands it to `init` as a `Device`. `ramdisk` serves its
blocks, `fs` runs Strata on top: copy-on-write, two alternating superblocks, so every change is one
atomic commit. A file or directory handle is a sending end of `fs`'s endpoint whose badge names the
node and the rights; `OPEN`/`CREATE` by name mint new ones, there is no `..` and no path.
`program_new` turns a memory object holding an ELF into a `Program` handle – that is how `init`
starts everything but the boot chain (`kernel/src/programs.rs`: init, log, ramdisk, fs).

The shell (DECISIONS 026) reads lines from the terminal (`userlib::terminal`) and starts the
programs init gave it a handle for, each with a copy of the terminal as handle 0: the terminal
speaks the log's protocol, so their `println!` lands on the screen. It waits in its mailbox for
the next line, the next Ctrl+C and every program's end at once (DECISIONS 027).

| Program | Kind | Handles it starts with | What it proves |
|---|---|---|---|
| `init` | first program | 0 console, 1–3 programs (log, ramdisk, fs), 4 screen, 5 disk, 6 keyboard ports, 7 keyboard interrupt | user space wires itself up; programs come from the disk |
| `ramdisk` | driver, service | 0 log, 1 block endpoint (receive), 2 disk (device) | blocks over IPC with lent pages |
| `fs` | service | 0 log, 1 files endpoint (receive), 2 block device (sending end to `ramdisk`) | Strata: copy-on-write files; directories and files as badged handles |
| `log` | service | 0 log endpoint (receive), 1 console | the only one that can print |
| `dir` (`directory`) | service | 0 log, 1 directory endpoint (receive) | names; parked lookups (reply handles) |
| `shout` | service | 0 log, 1 directory (registers itself) | `&mut` borrow and move work |
| `vandal` | attacker | 0 log, 1 vandal endpoint (receive) | writing into a `&` borrow faults |
| `hello` | program | 0 log | printing through `log` |
| `owner` | program | 0 log, 1 directory, 2 vandal | lent memory comes back; closed endpoints, timeouts, revoke |
| `giver` | attacker | 0 log, 1 directory | a moved page is gone |
| `intruder` | attacker | 0 log | forged handles and kernel reads fail |
| `display` | driver, service | 0 log, 1 directory, 2 screen (device) | a driver in user space; device memory, write-combining |
| `paint` | program | 0 log, 1 directory | drawing through `display` with lent memory (the boot test's screenshot checks it) |
| `keyboard` | driver | 0 log, 1 ports 0x60/0x64, 2 IRQ 1, 3 keys (sending end to `terminal`) | interrupts as answers in its mailbox; port I/O through a handle |
| `terminal` | service | 0 log, 1 directory, 2 terminal endpoint (receive) | typing shows up on the screen; line editing, history; output and lines for the shell |
| `shell` | program | 0 terminal, 1 directory, 2 `/bin` (read-only), 3 `/home` | a capability shell: it can start only what is in its `/bin` and see only its home; `ls`, `cat`, `echo >`, `mkdir`, `rm`, `cd`; programs' output goes where their handle 0 points; jobs, Ctrl+C; waits for everything at once |
| `count` | program | 0 output, 1 arguments (page of text) | arguments as a handle; something to run in the background and to stop |
| `ask` | program | 0 terminal | waits for a reply (a line) – and can be stopped all the same |

## Crates

| Crate | Builds for | What it is |
|---|---|---|
| `loader` | `x86_64-unknown-uefi` | UEFI app: loads the kernel, builds its page tables, leaves the firmware. Hand-written UEFI types in `loader/src/uefi/`. |
| `kernel` | `x86_64-unknown-none` | The kernel. Everything CPU-specific is in `kernel/src/arch/`. |
| `boot_info` | both + host | The loader→kernel contract: `BootInfo` (memory regions, ACPI root, core startup pages, framebuffer), address space layout. No UEFI types. |
| `acpi` | any + host | Just enough ACPI to find the CPU cores and the interrupt wiring (I/O APICs, ISA overrides): RSDP → XSDT/RSDT → MADT, checksums. Memory access via a trait. Unit-tested. |
| `strata` | any + host | The file system format: copy-on-write nodes and directories over a `Disk` trait, mount, commit, crash-tested. Used by `fs` and by `xtask` to build the disk image. |
| `elf` | any + host | Pure ELF parsing/loading/relocation, segment permissions. Unit-tested on the host. |
| `paging` | any + host | 4-level page tables: map 4 KiB/2 MiB pages with permissions and caching, translate, clear. Memory access via a trait. Unit-tested. |
| `frame_table` | any + host | Physical frame bookkeeping: state per frame, O(1) free list. Unit-tested. |
| `heap` | any + host | Heap allocator: size classes in self-aligned slabs (returned when empty) + page-backed large blocks. Used by the kernel and by `userlib`. Unit-tested. |
| `scheduling` | any + host | Run queue shared by all cores: round robin, a current and an idle task per core, sleeping, blocking, freeing exited tasks; core sets for up to 256 cores. Unit-tested. |
| `x86` | any + host | x86_64 formats as data (descriptors, exceptions, APIC/PIT registers, xAPIC and x2APIC IPIs, I/O APIC redirection entries, the page attribute table). Unit-tested. |
| `capability` | any + host | Handle tables (index + generation) and the mapping area for memory objects. Unit-tested. |
| `abi` | any + host | Kernel ↔ program contract: system call vector, numbers, registers, attach modes, error codes, badges, device info (pixel formats), port operations. |
| `userlib` | `x86_64-unknown-none` | What programs link against: typed IPC (`Memory`, `Attach`, `call`…; `Mailbox`, `send` and `Pending` for waiting on several things), `spawn`/`wait`/`watch`, opening devices, interrupts and ports, the directory, display, keyboard, terminal, block and files protocols, `program_new`, a 5×7 font, a heap (`alloc`), `println!`, panic handler. |
| `programs/*` | `x86_64-unknown-none` | User programs and services (table above): the boot chain embedded into the kernel, the rest on the disk image. |
| `xtask` | host | Build tool: `cargo xtask build / run / boot-test / test`; builds the disk image; types on the emulated keyboard and checks QEMU screenshots. |

Rule of thumb: logic that is "bytes in, bytes out" goes into a host-testable crate with unit tests;
code that executes privileged instructions stays in `kernel`/`loader` and is covered by the
QEMU boot tests (DECISIONS 009).

## Status and roadmap

Done:
- [x] UEFI loader, embedded relocatable kernel, ExitBootServices, `BootInfo`
- [x] Serial output, GDT/TSS/IDT, exception reports (double fault on its own stack)
- [x] APIC timer at 100 Hz, uptime
- [x] Host unit tests + QEMU boot/crash tests, cross-platform `cargo xtask`
- [x] Physical frame allocator: frame table with per-frame state (DECISIONS 014)
- [x] Own page tables, higher-half kernel with W^X, physical memory window, boot memory
      reclaimed (DECISIONS 015)
- [x] Kernel heap: `alloc` works – Box, Vec, String, BTreeMap (DECISIONS 016)
- [x] Preemptive kernel tasks: spawn, sleep, exit, round robin at 100 Hz (DECISIONS 017)
- [x] User mode: programs in ring 3 with own address spaces, system calls via `int 0x80`,
      faulty programs are stopped, not the kernel (DECISIONS 018)
- [x] Multi-core: every core the ACPI tables list is started and schedules tasks; per-core
      GDT/TSS/timer/idle task, TLB shootdown via IPIs (DECISIONS 019)
- [x] Capabilities + ownership IPC: handle tables, endpoints, `call`/`receive`/`reply`, memory
      moved or lent `&`/`&mut` – enforced by the page tables; `log` service (DECISIONS 020)
- [x] IPC without limits: reply handles, closed endpoints, timeouts, revoke per badge; `init`
      starts and wires up everything in user space, `directory` service (DECISIONS 021)
- [x] Screen: framebuffer from UEFI GOP, caching per mapping (PAT, write-combining), device
      memory as capabilities, `display` – the first driver in user space – and `paint`
      (DECISIONS 023)
- [x] Robustness: kernel bugs that provably touched no shared state end only their task, the
      boot task ends after boot (DECISIONS 024)
- [x] Keyboard: I/O APIC routing, interrupts delivered as IPC replies, I/O ports as a handle;
      `keyboard` driver and `terminal` in user space (DECISIONS 025)
- [x] Shell: reads commands from the terminal, starts only the programs it holds, shows their
      output and how they ended (DECISIONS 026)
- [x] Waiting for several things at once: `send` with answers in a mailbox – replies, children's
      ends, interrupts; lent memory outlives its lender; stopping cuts even a reply wait short
      (DECISIONS 027)
- [x] Files: Strata (own copy-on-write format, crash-tested), loaded by the loader as a ramdisk,
      `ramdisk` and `fs` services, directories and files as handles, programs loaded from disk,
      file commands in the shell (DECISIONS 028)

Next: decided together with the owner – candidates are the open `design` and `idea` issues.

Open work is tracked as GitHub issues (https://github.com/Z-kk-0/VibeCodedOs/issues): `roadmap`
for the next milestone, `design` for questions decided together with the owner, `limit` for the
known limits below, `idea` for things worth considering.

## Known limits (on purpose, for now)

- Multi-core (DECISIONS 019, 022): at most 256 cores. One run queue lock for all cores (timer
  ticks skip it when it's taken, so it scales to dozens of cores, but every voluntary switch
  waits for it); no CPU affinity. One shootdown request at a time (each covers a whole range).
- Heap addresses are never reused (on purpose, like memory objects; empty page tables are freed).
- Tasks: no priorities. Tasks block only for sleeping and IPC.
- Kernel bugs (DECISIONS 024): contained to their task only where interrupts were on (no lock
  held); a contained task leaks what its kernel stack owned. Anything else stops the machine.
- Programs: one task per program. Only the boot chain is in the kernel; the rest needs the disk.
- Files (DECISIONS 028): the disk lives in RAM – changes are gone at reboot. No paths, no rename,
  no cache; `fs` serves one request at a time, one block per call. Mount walks the whole disk.
- Lock order: nothing may touch the heap while holding the page table lock (the heap takes it).
- IPC (DECISIONS 020–022): memory objects ≤ 256 MiB; directory names are first come, first served.
- Upper-half top-level page table entries must all exist before the first program starts
  (they're copied, not shared) – `paging::map` panics otherwise; today all do.
- Screen (DECISIONS 023): one, in the firmware's mode, 32-bit RGB/BGR only. `display` handles one
  request at a time and copies whole areas (no double buffering).
- Device interrupts (DECISIONS 025): only the 16 ISA IRQs (more needs PCI); the level-triggered
  path is untested in QEMU. Keyboard: US and German layouts, no dead keys.
- `send` (DECISIONS 027): a sent call can't be taken back – it waits until a server takes it or
  its endpoint closes (no timeout). A mailbox's queue has no bound. Several readers of the
  terminal take turns for lines.
- Frames are handed out one at a time; nothing allocates physically contiguous blocks yet.
- Only tested in QEMU (q35). Real hardware: untested.
- `cargo xtask` firmware/QEMU discovery is tested on Windows and Linux (Mint); macOS paths are best effort.
