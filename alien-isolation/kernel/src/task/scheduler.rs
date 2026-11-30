use alloc::{collections::BTreeMap, sync::Arc};

use arch::hart_id;
use basic::sync::Mutex;
use interface::SchedulerDomain;
use shared_heap::DBox;
use spin::Once;
use task_meta::{TaskSchedulingInfo, TaskStatus};

use super::{processor::schedule, resource::TaskMetaExt};
use crate::{
    error::{AlienError, AlienResult},
    task::processor::current_task,
};
type Tid = usize;
static TASK_MAP: Mutex<BTreeMap<Tid, Arc<Mutex<TaskMetaExt>>>> = Mutex::new(BTreeMap::new());
pub(super) static GLOBAL_SCHEDULER: Once<Arc<dyn SchedulerDomain>> = Once::new();

#[macro_export]
macro_rules! global_scheduler {
    () => {
        GLOBAL_SCHEDULER.get().unwrap()
    };
}

pub fn set_scheduler(scheduler: Arc<dyn SchedulerDomain>) {
    GLOBAL_SCHEDULER.call_once(|| scheduler);
}

pub fn add_task(task_meta: Arc<Mutex<TaskMetaExt>>) {
    log::warn!("<add_task>: {:?}", task_meta.lock().tid());
    let scheduling_info = task_meta.lock().take_scheduling_info();
    TASK_MAP.lock().insert(scheduling_info.tid, task_meta);
    global_scheduler!().add_task(scheduling_info).unwrap();
}

pub fn fetch_task() -> Option<Arc<Mutex<TaskMetaExt>>> {
    let info = DBox::new(TaskSchedulingInfo::default());
    assert_eq!(info.domain_id(), 0);
    let scheduling_info = global_scheduler!().fetch_task(info).unwrap();
    assert_eq!(scheduling_info.domain_id(), 0);
    if scheduling_info.tid != usize::MAX {
        let task = TASK_MAP.lock().remove(&scheduling_info.tid).unwrap();
        task.lock().set_sched_info(scheduling_info);
        return Some(task);
    }
    None
}
pub static TASK_WAIT_QUEUE: Mutex<BTreeMap<Tid, Arc<Mutex<TaskMetaExt>>>> =
    Mutex::new(BTreeMap::new());
pub static TASK_EXIT_QUEUE: Mutex<BTreeMap<Tid, Arc<Mutex<TaskMetaExt>>>> =
    Mutex::new(BTreeMap::new());

pub fn wait_now() {
    let task = current_task().unwrap();
    task.lock().set_status(TaskStatus::Waiting);
    let tid = task.lock().tid();
    TASK_WAIT_QUEUE.lock().insert(tid, task);
    schedule();
}

pub fn wake_up_wait_task(tid: Tid) {
    let task = TASK_WAIT_QUEUE.lock().remove(&tid);
    if let Some(task) = task {
        // put the task into the global task queue
        task.lock().set_status(TaskStatus::Ready);
        add_task(task);
    }
}

pub fn yield_now() {
    let task = current_task().unwrap();
    task.lock().set_status(TaskStatus::Ready);
    let tid = task.lock().tid();
    log::warn!("yield_now: {:?}", tid);
    schedule();
}

pub fn exit_now() {
    let task = current_task().unwrap();
    let tid = task.lock().tid();
    task.lock().set_status(TaskStatus::Zombie);
    TASK_EXIT_QUEUE.lock().insert(tid, task);
    schedule();
}

pub fn remove_task(tid: Tid) {
    let task = TASK_EXIT_QUEUE.lock().remove(&tid).unwrap();
    let status = task.lock().status();
    assert_eq!(status, TaskStatus::Terminated);
    assert_eq!(Arc::strong_count(&task), 1);
}

pub fn is_task_exit(tid: Tid) -> bool {
    let guard = TASK_EXIT_QUEUE.lock();
    let task = guard.get(&tid);
    if let Some(task) = task {
        let status = task.lock().status();
        let ref_count = Arc::strong_count(task);
        return status == TaskStatus::Terminated && ref_count == 1;
    }
    false
}

pub fn set_task_priority(nice: i8) {
    let task = current_task().unwrap();
    let tid = task.lock().tid();
    task.lock().scheduling_info.as_mut().unwrap().set_nice(nice);
    println_color!(32, "tid: {}, set_task_priority: {:?}", tid, nice);
}

pub fn get_task_priority() -> i8 {
    let task = current_task().unwrap();
    let guard = task.lock();
    guard.scheduling_info.as_ref().unwrap().nice()
}

pub fn set_task_affinity(mask: usize) -> AlienResult<()> {
    let topology = platform::cpu_topology();
    let online = topology.online_mask();
    let x100 = topology.x100_mask & online;
    let a100 = topology.a100_mask & online;

    // A task may be restricted within one core class, but it must not mix
    // X100 and A100: the two classes have incompatible VLEN semantics.
    if mask == 0
        || mask & !online != 0
        || mask & (x100 | a100) != mask
        || (mask & x100 != 0 && mask & a100 != 0)
    {
        return Err(AlienError::EINVAL);
    }

    let task = current_task().ok_or(AlienError::EINVAL)?;
    let mut guard = task.lock();
    let old_mask = guard
        .scheduling_info
        .as_ref()
        .map(|info| info.cpus_allowed)
        .ok_or(AlienError::EINVAL)?;
    let old_is_ai = old_mask & a100 != 0;
    let new_is_ai = mask & a100 != 0;
    if guard.vector_used && old_is_ai != new_is_ai {
        return Err(AlienError::EINVAL);
    }
    guard.scheduling_info.as_mut().unwrap().cpus_allowed = mask;
    Ok(())
}

pub fn get_task_affinity() -> AlienResult<usize> {
    let task = current_task().ok_or(AlienError::EINVAL)?;
    let guard = task.lock();
    guard
        .scheduling_info
        .as_ref()
        .map(|info| info.cpus_allowed)
        .ok_or(AlienError::EINVAL)
}

pub fn get_task_cpu() -> usize {
    hart_id()
}

pub fn clear_vector_state() -> AlienResult<()> {
    let task = current_task().ok_or(AlienError::EINVAL)?;
    task.lock().clear_vector_state();
    Ok(())
}
