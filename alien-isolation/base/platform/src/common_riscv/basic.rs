use core::{cmp::min, fmt::Debug, ops::Range};

use fdt::Fdt;

const MEMORY: &str = "memory";
const PLIC: &str = "plic";
const CLINT: &str = "clint";
const CHOSE: &str = "chosen";

/// Machine basic information
#[derive(Clone)]
pub struct MachineInfo {
    /// Machine model
    pub model: [u8; 32],
    /// Number of CPUs
    pub smp: usize,
    /// Memory range
    pub memory: Range<usize>,
    /// PLIC information
    pub plic: Range<usize>,
    /// CLINT information
    pub clint: Range<usize>,
    /// Initrd information
    pub initrd: Option<Range<usize>>,
    /// Kernel command line
    pub bootargs: Option<[u8; 255]>,
    pub bootargs_len: usize,
}

impl Debug for MachineInfo {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        let index = self.model.iter().position(|&x| x == 0).unwrap_or(32);
        let model = core::str::from_utf8(&self.model[..index]).unwrap();
        writeln!(
            f,
            "This is a device tree representation of a {} machine",
            model
        )
        .unwrap();
        writeln!(f, "SMP:    {}", self.smp).unwrap();
        writeln!(
            f,
            "Memory: {:#x}..{:#x}",
            self.memory.start, self.memory.end
        )
        .unwrap();
        writeln!(f, "PLIC:   {:#x}..{:#x}", self.plic.start, self.plic.end).unwrap();
        writeln!(f, "CLINT:  {:#x}..{:#x}", self.clint.start, self.clint.end).unwrap();
        writeln!(f, "Initrd: {:#x?}", self.initrd).unwrap();
        let bootargs = self
            .bootargs
            .as_ref()
            .map(|x| core::str::from_utf8(&x[..self.bootargs_len]).unwrap());
        writeln!(f, "Bootargs: {:?}", bootargs).unwrap();
        Ok(())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CpuClass {
    X100,
    A100,
    Unknown,
}

/// Hart classes and masks derived from the control device tree.
#[derive(Clone, Copy, Debug, Default)]
pub struct CpuTopology {
    /// CPUs present in the device tree, regardless of `CPU_NUM`.
    pub present_mask: usize,
    /// CPUs whose `riscv,isa` advertises the V extension.
    pub vector_mask: usize,
    pub x100_mask: usize,
    pub a100_mask: usize,
}

impl CpuTopology {
    /// CPUs that this build is allowed to start.
    pub fn online_mask(&self) -> usize {
        let mask = if config::CPU_NUM >= usize::BITS as usize {
            usize::MAX
        } else {
            (1usize << config::CPU_NUM) - 1
        };
        self.present_mask & mask
    }

    pub fn class(&self, hart: usize) -> CpuClass {
        let bit = 1usize << hart;
        if self.a100_mask & bit != 0 {
            CpuClass::A100
        } else if self.x100_mask & bit != 0 {
            CpuClass::X100
        } else {
            CpuClass::Unknown
        }
    }

    pub fn has_vector(&self, hart: usize) -> bool {
        self.vector_mask & (1usize << hart) != 0
    }
}

/// Parse CPU nodes and classify them as X100 or A100.
///
/// The board control DTB describes A100 nodes without a vendor `compatible`
/// string, so classification also looks at `riscv,isa`: X100 advertises H,
/// A100 does not. `allow_a100` must only be set on a real K3 board, otherwise
/// a QEMU CPU without H would be misclassified.
pub fn cpu_topology_from_dtb(ptr: usize, allow_a100: bool) -> CpuTopology {
    let mut topology = CpuTopology::default();
    let Ok(fdt) = (unsafe { Fdt::from_ptr(ptr as *const u8) }) else {
        return topology;
    };

    for cpu in fdt.cpus() {
        let hart = cpu.ids().first();
        if hart >= config::MAX_CPU_NUM {
            continue;
        }
        if matches!(
            cpu.property("status").and_then(|p| p.as_str()),
            Some("disabled")
        ) {
            continue;
        }

        let bit = 1usize << hart;
        topology.present_mask |= bit;

        let isa = cpu
            .property("riscv,isa")
            .and_then(|p| p.as_str())
            .unwrap_or("");
        if isa.contains('v') {
            topology.vector_mask |= bit;
        }

        let ai_property = cpu
            .property("cpu-ai")
            .and_then(|p| p.as_str())
            .map(|value| value.eq_ignore_ascii_case("true"))
            .unwrap_or(false);
        let ai_compatible = cpu
            .property("compatible")
            .map(|p| p.value.windows(13).any(|w| w == b"spacemit,a100"))
            .unwrap_or(false);
        let is_a100 = allow_a100
            && (ai_property || ai_compatible || (isa.contains('v') && !isa.contains('h')));

        if is_a100 {
            topology.a100_mask |= bit;
        } else {
            topology.x100_mask |= bit;
        }
    }

    topology
}

/// Get machine information from a device-tree
pub fn machine_info_from_dtb(ptr: usize) -> MachineInfo {
    let fdt = unsafe { Fdt::from_ptr(ptr as *const u8).unwrap() };
    walk_dt(fdt)
}

// Walk the device-tree and get machine information
fn walk_dt(fdt: Fdt) -> MachineInfo {
    let mut machine = MachineInfo {
        model: [0; 32],
        smp: 0,
        memory: 0..0,
        plic: 0..0,
        clint: 0..0,
        initrd: None,
        bootargs: None,
        bootargs_len: 0,
    };
    let x = fdt.root();
    machine.smp = fdt.cpus().count();
    let res = fdt.chosen().bootargs().map(|x| {
        let mut tmp = [0; 255];
        let bootargs = x.as_bytes();
        let len = min(bootargs.len(), tmp.len());
        tmp[0..len].copy_from_slice(&bootargs[..len]);
        (tmp, len)
    });
    if let Some((bootargs, len)) = res {
        machine.bootargs = Some(bootargs);
        machine.bootargs_len = len;
    }
    let model = x.model().as_bytes();
    let len = min(model.len(), machine.model.len());
    machine.model[0..len].copy_from_slice(&model[..len]);
    for node in fdt.all_nodes() {
        if node.name.starts_with(MEMORY) {
            let reg = node.reg().unwrap();
            reg.for_each(|x| {
                machine.memory = Range {
                    start: x.starting_address as usize,
                    end: x.starting_address as usize + x.size.unwrap(),
                }
            })
        } else if node.name.starts_with(PLIC) {
            let reg = node.reg().unwrap();
            reg.for_each(|x| {
                machine.plic = Range {
                    start: x.starting_address as usize,
                    end: x.starting_address as usize + x.size.unwrap(),
                }
            })
        } else if node.name.starts_with(CLINT) {
            let reg = node.reg().unwrap();
            reg.for_each(|x| {
                machine.clint = Range {
                    start: x.starting_address as usize,
                    end: x.starting_address as usize + x.size.unwrap(),
                }
            })
        } else if node.name.starts_with(CHOSE) {
            let initrd_start = node.property("linux,initrd-start");
            if initrd_start.is_none() {
                continue;
            }
            let initrd_start = initrd_start.unwrap();
            let initrd_end = node.property("linux,initrd-end").unwrap();
            let initrd_start = initrd_start.as_usize().unwrap();
            let initrd_end = initrd_end.as_usize().unwrap();
            machine.initrd = Some(Range {
                start: initrd_start,
                end: initrd_end,
            });
        }
    }
    machine
}
