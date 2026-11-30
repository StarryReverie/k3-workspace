//! Save and restore the user vector register file around traps.

use core::arch::global_asm;

use arch::ExtSstatus;

use crate::task::{
    current_task,
    resource::{VectorCsrs, VectorState},
};

global_asm!(include_str!("./vector.asm"));

extern "C" {
    fn save_vector_state(data: *mut u8, csrs: *mut VectorCsrs);
    fn restore_vector_state(data: *const u8, csrs: *mut VectorCsrs);
}

/// Save the current task's vector state when the user left it dirty.
///
/// `sstatus.VS == Dirty` means the user executed at least one vector
/// instruction since the last trap. The buffer is allocated lazily, so tasks
/// that never use RVV pay no 4 KiB cost.
pub fn save_current() {
    if ExtSstatus::read().vs() != 3 {
        return;
    }
    let Some(task) = current_task() else {
        return;
    };

    let mut guard = task.lock();
    let state: &mut VectorState = guard.ensure_vector_state();
    unsafe {
        save_vector_state(state.data.as_mut_ptr(), &mut state.csrs);
    }
    guard.vector_used = true;
}

/// Restore the vector state of the task that is about to return to user mode.
pub fn restore_current() {
    let Some(task) = current_task() else {
        return;
    };

    let mut guard = task.lock();
    let Some(state) = guard.vector_state.as_mut() else {
        return;
    };

    // The live sstatus must allow vector instructions while the assembly
    // helper writes the register file.
    let mut sstatus = ExtSstatus::read();
    sstatus.set_vs(3);
    sstatus.set_fs(3);
    sstatus.write();

    unsafe {
        restore_vector_state(state.data.as_ptr(), &mut state.csrs);
    }
}
