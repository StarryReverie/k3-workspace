use basic::{AlienError, AlienResult};

use crate::processor::current_task;

pub fn do_sched_setaffinity(pid: usize, mask: usize) -> AlienResult<isize> {
    let task = current_task().ok_or(AlienError::EINVAL)?;
    if pid != 0 && pid != task.pid() {
        return Err(AlienError::EINVAL);
    }

    basic::set_task_affinity(mask)?;
    // Let the scheduler place the task on its new core class before the
    // syscall returns. This makes `ai` safe before it execs a vector target.
    basic::yield_now()?;
    Ok(0)
}

pub fn do_sched_getaffinity(pid: usize) -> AlienResult<usize> {
    let task = current_task().ok_or(AlienError::EINVAL)?;
    if pid != 0 && pid != task.pid() {
        return Err(AlienError::EINVAL);
    }
    basic::get_task_affinity()
}

pub fn do_getcpu() -> AlienResult<usize> {
    basic::current_cpu()
}
