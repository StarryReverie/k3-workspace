mod processor;
pub(crate) mod resource;
mod scheduler;

use alloc::sync::Arc;
use core::arch::global_asm;

use arch::hart_id;
use basic::{sync::Once, task::TaskContext};
use interface::{SchedulerDomain, TaskDomain};
use ksync::Mutex;
pub use processor::{current_task, current_tid};
pub use scheduler::{
    clear_vector_state, exit_now, get_task_affinity, get_task_cpu, get_task_priority, is_task_exit,
    remove_task, set_task_affinity, set_task_priority, wait_now, wake_up_wait_task, yield_now,
};
use task_meta::{TaskMeta, TaskStatus};

use crate::{
    error::AlienResult,
    task::{resource::TaskMetaExt, scheduler::TASK_WAIT_QUEUE},
};

global_asm!(include_str!("switch.asm"));

extern "C" {
    fn __switch(now: *mut TaskContext, next: *const TaskContext);
}

#[inline(always)]
pub fn switch(now: *mut TaskContext, next: *const TaskContext) {
    unsafe {
        __switch(now, next);
    }
}

pub static TASK_DOMAIN: Once<Arc<dyn TaskDomain>> = Once::new();
#[macro_export]
macro_rules! task_domain {
    () => {
        $crate::task::TASK_DOMAIN.get_must()
    };
}

pub fn register_scheduler_domain(scheduler_domain: Arc<dyn SchedulerDomain>) {
    scheduler::set_scheduler(scheduler_domain);
}

pub fn register_task_domain(task_domain: Arc<dyn TaskDomain>) {
    TASK_DOMAIN.call_once(|| task_domain);
}

pub fn run_task() {
    processor::cpu_loop();
}

pub fn add_one_task(mut task_meta: TaskMeta, is_kthread: bool) -> AlienResult<usize> {
    // Threads and kernel threads historically used `usize::MAX` to mean
    // "any CPU". With heterogeneous cores that would place them on A100,
    // so unqualified tasks default to the X100 mask.
    if task_meta.scheduling_info.cpus_allowed == usize::MAX {
        let topology = platform::cpu_topology();
        let x100 = topology.x100_mask & topology.online_mask();
        task_meta.scheduling_info.cpus_allowed = if x100 != 0 { x100 } else { 1 };
    }

    let mut task_meta_ext = TaskMetaExt::new(task_meta, is_kthread);
    let kstack_top = task_meta_ext.kstack.top();

    task_meta_ext.set_status(TaskStatus::Waiting);
    let tid = task_meta_ext.tid();
    let task = Arc::new(Mutex::new(task_meta_ext));
    TASK_WAIT_QUEUE.lock().insert_waiting(tid, task);

    Ok(kstack_top.as_usize())
}

pub fn synchronize_rcu() {
    let task = current_task();
    if task.is_none() {
        return;
    }
    let task = task.expect("no current task");
    let topology = platform::cpu_topology();
    let online = topology.online_mask();
    let mut guard = task.lock();
    let old_cpus_allowed = guard.scheduling_info.as_ref().unwrap().cpus_allowed;
    // Keep RCU synchronization inside the task's own core class. Moving a
    // normal task to A100 here would violate the VLEN separation.
    let sync_mask = if old_cpus_allowed & topology.a100_mask != 0 {
        topology.a100_mask & online
    } else {
        topology.x100_mask & online
    };
    guard.scheduling_info.as_mut().unwrap().cpus_allowed = sync_mask;
    // println!("set cpus_allowed to {:#x}", sync_mask);
    drop(guard);
    loop {
        let mut guard = task.lock();
        let cpu_id = hart_id();
        let mut cpus_allowed = guard.scheduling_info.as_ref().unwrap().cpus_allowed;
        cpus_allowed &= !(1 << cpu_id);
        if cpus_allowed == CPU_OK {
            // println!("synchronize_rcu done");
            guard.scheduling_info.as_mut().unwrap().cpus_allowed = old_cpus_allowed;
            break;
        }
        guard.scheduling_info.as_mut().unwrap().cpus_allowed = cpus_allowed;
        // println!("synchronize_rcu cpus_allowed: {}", cpus_allowed);
        drop(guard);
        yield_now();
    }
}

#[cfg(vf2)]
const CPU_OK: usize = 1;

#[cfg(not(vf2))]
const CPU_OK: usize = 0;
