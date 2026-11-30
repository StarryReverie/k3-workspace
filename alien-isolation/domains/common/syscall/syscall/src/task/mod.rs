mod ipc;
mod resource;

use alloc::sync::Arc;

use basic::{AlienError, AlienResult};
use interface::TaskDomain;
pub use ipc::*;
use log::info;
pub use resource::*;

pub fn sys_clone(
    task_domain: &Arc<dyn TaskDomain>,
    flag: usize,
    stack: usize,
    ptid: usize,
    tls: usize,
    ctid: usize,
) -> AlienResult<isize> {
    task_domain.do_clone(flag, stack, ptid, tls, ctid)
}

pub fn sys_wait4(
    task_domain: &Arc<dyn TaskDomain>,
    pid: usize,
    status: usize,
    options: usize,
    rusage: usize,
) -> AlienResult<isize> {
    task_domain.do_wait4(pid as isize, status, options as u32, rusage)
}

pub fn sys_execve(
    task_domain: &Arc<dyn TaskDomain>,
    filename_ptr: usize,
    argv_ptr: usize,
    envp_ptr: usize,
) -> AlienResult<isize> {
    task_domain.do_execve(filename_ptr, argv_ptr, envp_ptr)
}

pub fn sys_yield() -> AlienResult<isize> {
    basic::yield_now()?;
    Ok(0)
}

pub fn sys_set_tid_address(task_domain: &Arc<dyn TaskDomain>, tidptr: usize) -> AlienResult<isize> {
    task_domain.do_set_tid_address(tidptr)
}

pub fn sys_getuid(_task_domain: &Arc<dyn TaskDomain>) -> AlienResult<isize> {
    Ok(0)
}

pub fn sys_set_pgid(_task_domain: &Arc<dyn TaskDomain>) -> AlienResult<isize> {
    Ok(0)
}

pub fn sys_get_pgid(_task_domain: &Arc<dyn TaskDomain>) -> AlienResult<isize> {
    Ok(0)
}

pub fn sys_set_sid(_task_domain: &Arc<dyn TaskDomain>) -> AlienResult<isize> {
    Ok(0)
}

pub fn sys_get_pid(task_domain: &Arc<dyn TaskDomain>) -> AlienResult<isize> {
    task_domain.current_pid().map(|pid| pid as isize)
}

pub fn sys_get_ppid(task_domain: &Arc<dyn TaskDomain>) -> AlienResult<isize> {
    task_domain.current_ppid().map(|ppid| ppid as isize)
}

pub fn sys_get_euid(_task_domain: &Arc<dyn TaskDomain>) -> AlienResult<isize> {
    Ok(0)
}

pub fn sys_get_gid(_task_domain: &Arc<dyn TaskDomain>) -> AlienResult<isize> {
    Ok(0)
}

pub fn sys_get_egid(_task_domain: &Arc<dyn TaskDomain>) -> AlienResult<isize> {
    Ok(0)
}

pub fn sys_get_tid() -> AlienResult<isize> {
    basic::current_tid().map(|tid| tid.unwrap() as isize)
}

pub fn sys_exit(task_domain: &Arc<dyn TaskDomain>, status: usize) -> AlienResult<isize> {
    info!("<sys_exit> status: {}", status);
    task_domain.do_exit(status as isize)
}

pub fn sys_exit_group(task_domain: &Arc<dyn TaskDomain>, status: usize) -> AlienResult<isize> {
    info!("<sys_exit_group> status: {}", status);
    task_domain.do_exit(status as isize)
}

pub fn sys_set_priority(
    task_domain: &Arc<dyn TaskDomain>,
    which: usize,
    who: usize,
    prio: usize,
) -> AlienResult<isize> {
    task_domain.do_set_priority(which as i32, who as u32, prio as i32)?;
    Ok(0)
}

pub fn sys_get_priority(
    task_domain: &Arc<dyn TaskDomain>,
    which: usize,
    who: usize,
) -> AlienResult<isize> {
    task_domain
        .do_get_priority(which as i32, who as u32)
        .map(|prio| prio as isize)
}

pub fn sys_sched_setaffinity(
    task_domain: &Arc<dyn TaskDomain>,
    pid: usize,
    cpusetsize: usize,
    mask_ptr: usize,
) -> AlienResult<isize> {
    if cpusetsize < core::mem::size_of::<usize>() || mask_ptr == 0 {
        return Err(AlienError::EINVAL);
    }
    let mask: usize = task_domain.read_val_from_user(mask_ptr)?;
    task_domain.do_sched_setaffinity(pid, mask)
}

pub fn sys_sched_getaffinity(
    task_domain: &Arc<dyn TaskDomain>,
    pid: usize,
    cpusetsize: usize,
    mask_ptr: usize,
) -> AlienResult<isize> {
    if cpusetsize < core::mem::size_of::<usize>() || mask_ptr == 0 {
        return Err(AlienError::EINVAL);
    }
    let mask = task_domain.do_sched_getaffinity(pid)?;
    task_domain.write_val_to_user(mask_ptr, &mask)?;
    Ok(0)
}

pub fn sys_getcpu(
    task_domain: &Arc<dyn TaskDomain>,
    cpu_ptr: usize,
    node_ptr: usize,
    _tcache: usize,
) -> AlienResult<isize> {
    let cpu = task_domain.do_getcpu()? as u32;
    if cpu_ptr != 0 {
        task_domain.write_val_to_user(cpu_ptr, &cpu)?;
    }
    if node_ptr != 0 {
        let node: u32 = 0;
        task_domain.write_val_to_user(node_ptr, &node)?;
    }
    Ok(0)
}

/// See https://man7.org/linux/man-pages/man2/sigaltstack.2.html
pub fn sys_sigaltstack(task: &Arc<dyn TaskDomain>, uss: usize, uoss: usize) -> AlienResult<isize> {
    task.do_signal_stack(uss, uoss)
}

pub fn sys_futex(
    task_domain: &Arc<dyn TaskDomain>,
    uaddr: usize,
    futex_op: usize,
    val: usize,
    val2: usize,
    uaddr2: usize,
    val3: usize,
) -> AlienResult<isize> {
    task_domain.do_futex(
        uaddr,
        futex_op as u32,
        val as u32,
        val2,
        uaddr2,
        val3 as u32,
    )
}
