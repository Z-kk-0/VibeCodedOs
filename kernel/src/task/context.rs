//! What the kernel keeps per task: its stacks, where its CPU state is saved
//! while it isn't running, and – for user programs – its address space.

use crate::arch::InterruptFrame;
use crate::ipc::Process;
use crate::memory::paging;
use crate::memory::stacks::KernelStack;
use alloc::boxed::Box;
use core::mem::size_of;
use core::ptr::null_mut;
use core::sync::atomic::{AtomicBool, Ordering};

/// A task's name, for the kernel's own messages. Kept inline: programs
/// made at run time (DECISIONS.md, 028) have names no `&'static str` holds.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct TaskName {
    bytes: [u8; 16],
    length: u8,
}

impl TaskName {
    pub fn as_str(&self) -> &str {
        // Cut at a character boundary in `from`.
        core::str::from_utf8(&self.bytes[..usize::from(self.length)]).unwrap_or("?")
    }
}

impl From<&str> for TaskName {
    /// The first 16 bytes of `name`, cut at a character boundary.
    fn from(name: &str) -> Self {
        let mut length = name.len().min(16);
        while !name.is_char_boundary(length) {
            length -= 1;
        }
        let mut bytes = [0; 16];
        bytes[..length].copy_from_slice(&name.as_bytes()[..length]);
        Self {
            bytes,
            length: length as u8,
        }
    }
}

impl core::fmt::Display for TaskName {
    fn fmt(&self, formatter: &mut core::fmt::Formatter) -> core::fmt::Result {
        formatter.write_str(self.as_str())
    }
}

/// 16 KiB, with unmapped guard pages below (`memory::stacks`).
pub const KERNEL_STACK_PAGES: usize = 4;

pub struct TaskContext {
    pub name: TaskName,
    /// The task's `InterruptFrame`, on its kernel stack. Null for the boot
    /// task until it is switched away from for the first time.
    pub saved_frame: *mut InterruptFrame,
    /// Where interrupts from user mode land (TSS ring-0 stack). 0 for the
    /// boot task, which never runs in user mode.
    pub kernel_stack_top: u64,
    /// `Some` for user programs: their address space and handles. Kernel
    /// tasks use the kernel's own address space.
    pub process: Option<Process>,
    /// Set while a core switches away from this task and is still on its
    /// stack; the interrupt stub clears it (DECISIONS.md, 019). Boxed: the
    /// stub writes to it after the scheduler lock is released, when the
    /// run queue may already have moved this context.
    pub leaving: Box<AtomicBool>,
    /// The kernel's own tasks – boot and the idle tasks. A kernel bug in
    /// one of them always stops the machine (DECISIONS.md, 024).
    pub essential: bool,
    /// Freed together with the task. `None` for the boot task, which keeps
    /// running on the kernel's boot stack.
    _kernel_stack: Option<KernelStack>,
}

// SAFETY: `saved_frame` points into the task's own stack, which belongs to
// this context and goes wherever it goes.
unsafe impl Send for TaskContext {}

impl TaskContext {
    /// The code that is running right now: the boot code, or a started
    /// core's startup code becoming its idle task. Essential.
    pub fn running(name: &'static str) -> Self {
        Self {
            name: TaskName::from(name),
            saved_frame: null_mut(),
            kernel_stack_top: 0,
            process: None,
            leaving: Box::new(AtomicBool::new(false)),
            essential: true,
            _kernel_stack: None,
        }
    }

    /// A kernel task that will start with `entry(argument)`.
    pub fn new_kernel(name: TaskName, entry: extern "sysv64" fn(u64) -> !, argument: u64) -> Self {
        Self::with_first_frame(name, None, |stack_pointer| {
            InterruptFrame::for_new_kernel_task(entry, argument, stack_pointer)
        })
    }

    /// A user program that will start at `entry` with `user_stack_pointer`.
    pub fn new_user(name: TaskName, entry: u64, user_stack_pointer: u64, process: Process) -> Self {
        Self::with_first_frame(name, Some(process), |_| {
            InterruptFrame::for_new_user_task(entry, user_stack_pointer)
        })
    }

    /// Whether no core is on this task's stack anymore, so it may run
    /// elsewhere or be freed.
    pub fn is_off_every_core(&self) -> bool {
        !self.leaving.load(Ordering::Acquire)
    }

    /// The page tables to switch to when this task runs.
    pub fn page_table_root(&self) -> u64 {
        self.process
            .as_ref()
            .map_or_else(paging::kernel_root, |process| process.space.root())
    }

    /// Allocates the kernel stack and puts the task's first frame on top.
    fn with_first_frame(
        name: TaskName,
        process: Option<Process>,
        first_frame: impl FnOnce(u64) -> InterruptFrame,
    ) -> Self {
        let stack = KernelStack::new(KERNEL_STACK_PAGES).expect("out of memory for a kernel stack");
        let top = stack.top();
        // At a function's first instruction the ABI expects rsp + 8 to be
        // 16-byte aligned, as if a return address had just been pushed.
        // Kernel task entries never return, so that slot just holds 0.
        let stack_pointer = top - 8;
        let frame = (stack_pointer - size_of::<InterruptFrame>() as u64) as *mut InterruptFrame;
        // SAFETY: both writes land inside `stack`, which we own; the frame
        // sits right below the stack pointer a kernel task starts with.
        unsafe {
            (stack_pointer as *mut u64).write(0);
            frame.write(first_frame(stack_pointer));
        }
        Self {
            name,
            saved_frame: frame,
            kernel_stack_top: top,
            process,
            leaving: Box::new(AtomicBool::new(false)),
            essential: false,
            _kernel_stack: Some(stack),
        }
    }
}
