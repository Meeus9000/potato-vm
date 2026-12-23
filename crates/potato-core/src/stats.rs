//! What the VM uses of this PC, as Windows counts it for QEMU.

use std::{
    fs, thread,
    time::{Duration, Instant},
};

use crate::{Vm, host, temporary};

/// The VM's use of this PC at one moment.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Stats {
    /// Nothing while the VM is off.
    pub load: Option<Load>,
    /// Size of the macOS disk file, in bytes.
    pub disk: u64,
    /// Free space on the drive of that file, in GB.
    pub free_gb: Option<u64>,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Load {
    /// Share of all processor cores of this PC, from 0 to 100, as in Task Manager.
    pub cpu: f64,
    /// Bytes of this PC's memory. It includes the graphics card and QEMU itself,
    /// so it can be more than the settings give to macOS.
    pub memory: u64,
    /// All memory of this PC, in bytes.
    pub pc_memory: u64,
    /// Bytes per second.
    pub read: u64,
    pub written: u64,
    pub uptime: Duration,
}

/// Measures again and again. Speeds are the average since the last time.
#[derive(Default)]
pub struct Monitor(Option<Running>);

struct Running {
    process: process::Process,
    last: Counters,
    time: Instant,
}

/// Totals since the process started.
#[derive(Debug, Clone, Copy, Default)]
struct Counters {
    cpu: Duration,
    memory: u64,
    read: u64,
    written: u64,
    uptime: Duration,
}

impl Monitor {
    /// `on` tells whether the VM runs. Its process is only looked up then.
    pub fn measure(&mut self, vm: &Vm, on: bool) -> Stats {
        if !on {
            self.0 = None;
        }
        let load = self.load(vm, on);
        let disk = vm.disk();
        Stats {
            load,
            disk: fs::metadata(&disk).map_or(0, |data| data.len()),
            free_gb: disk.parent().and_then(host::free_disk_gb),
        }
    }

    fn load(&mut self, vm: &Vm, on: bool) -> Option<Load> {
        if on && self.0.is_none() {
            // A temporary Mac has a process of its own.
            let temporary = temporary::running(vm);
            let vm = temporary.as_ref().unwrap_or(vm);
            self.0 = Running::new(process::Process::open(vm.process()?)?);
        }
        let load = self.0.as_mut()?.load();
        if load.is_none() {
            self.0 = None;
        }
        load
    }
}

impl Running {
    fn new(process: process::Process) -> Option<Self> {
        Some(Self {
            last: process.counters()?,
            process,
            time: Instant::now(),
        })
    }

    fn load(&mut self) -> Option<Load> {
        let now = self.process.counters()?;
        let time = self.time.elapsed();
        let cores = thread::available_parallelism().map_or(1, usize::from);
        let pc_memory = host::memory().map_or(0, |(_, all)| all);
        let load = Load {
            pc_memory,
            ..compare(self.last, now, time, cores)
        };
        self.last = now;
        self.time = Instant::now();
        Some(load)
    }
}

fn compare(last: Counters, now: Counters, time: Duration, cores: usize) -> Load {
    let seconds = time.as_secs_f64().max(0.001);
    let busy = now.cpu.saturating_sub(last.cpu).as_secs_f64();
    let speed = |last: u64, now: u64| (now.saturating_sub(last) as f64 / seconds) as u64;
    Load {
        cpu: (busy / seconds / cores as f64 * 100.0).clamp(0.0, 100.0),
        memory: now.memory,
        pc_memory: 0,
        read: speed(last.read, now.read),
        written: speed(last.written, now.written),
        uptime: now.uptime,
    }
}

#[cfg(windows)]
mod process {
    use std::{ptr, time::Duration};

    use windows_sys::Win32::{
        Foundation::{CloseHandle, FILETIME, HANDLE, WAIT_TIMEOUT},
        System::{
            ProcessStatus::{K32GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS},
            SystemInformation::GetSystemTimeAsFileTime,
            Threading::{
                GetProcessIoCounters, GetProcessTimes, IO_COUNTERS, OpenProcess,
                PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SYNCHRONIZE, QueryFullProcessImageNameW,
                WaitForSingleObject,
            },
        },
    };

    use super::Counters;

    pub struct Process(HANDLE);

    // SAFETY: a process handle works on every thread.
    unsafe impl Send for Process {}

    impl Drop for Process {
        fn drop(&mut self) {
            // SAFETY: `open` made the handle, and nothing else closes it.
            unsafe { CloseHandle(self.0) };
        }
    }

    impl Process {
        /// Only opens QEMU. The number can be from an old file, and belong to
        /// another program now.
        pub fn open(id: u32) -> Option<Self> {
            let process = Self::open_any(id)?;
            let name = process.name()?.to_lowercase();
            name.rsplit('\\')
                .next()?
                .starts_with("qemu-system")
                .then_some(process)
        }

        pub(super) fn open_any(id: u32) -> Option<Self> {
            let access = PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_SYNCHRONIZE;
            // SAFETY: there are no pointers.
            let handle = unsafe { OpenProcess(access, 0, id) };
            (!handle.is_null()).then_some(Self(handle))
        }

        fn name(&self) -> Option<String> {
            let mut text = [0; 1024];
            let mut size = text.len() as u32;
            // SAFETY: `size` is the length of the buffer.
            let ok = unsafe { QueryFullProcessImageNameW(self.0, 0, text.as_mut_ptr(), &mut size) };
            (ok != 0).then(|| String::from_utf16_lossy(&text[..size as usize]))
        }

        /// Nothing once the process has ended.
        pub fn counters(&self) -> Option<Counters> {
            let none = FILETIME::default();
            let (mut start, mut end, mut kernel, mut user, mut now) =
                (none, none, none, none, none);
            let mut memory = PROCESS_MEMORY_COUNTERS {
                cb: size_of::<PROCESS_MEMORY_COUNTERS>() as u32,
                ..Default::default()
            };
            let mut io = IO_COUNTERS::default();
            // SAFETY: the handle is open, all pointers are to structs of the right
            // type, and `cb` is the size of the one that needs it.
            let ok = unsafe {
                GetSystemTimeAsFileTime(ptr::from_mut(&mut now));
                WaitForSingleObject(self.0, 0) == WAIT_TIMEOUT
                    && GetProcessTimes(self.0, &mut start, &mut end, &mut kernel, &mut user) != 0
                    && K32GetProcessMemoryInfo(self.0, &mut memory, memory.cb) != 0
                    && GetProcessIoCounters(self.0, &mut io) != 0
            };
            ok.then(|| Counters {
                cpu: time(kernel) + time(user),
                memory: memory.WorkingSetSize as u64,
                read: io.ReadTransferCount,
                written: io.WriteTransferCount,
                uptime: time(now).saturating_sub(time(start)),
            })
        }
    }

    /// Windows counts in steps of 100 ns.
    fn time(time: FILETIME) -> Duration {
        let steps = u64::from(time.dwHighDateTime) << 32 | u64::from(time.dwLowDateTime);
        const SECOND: u64 = 10_000_000;
        Duration::new(steps / SECOND, (steps % SECOND) as u32 * 100)
    }
}

#[cfg(not(windows))]
mod process {
    use super::Counters;

    pub struct Process;

    impl Process {
        pub fn open(_id: u32) -> Option<Self> {
            None
        }

        pub fn counters(&self) -> Option<Counters> {
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn turns_totals_into_speeds() {
        let last = Counters {
            cpu: Duration::from_secs(10),
            read: 1000,
            written: 500,
            ..Default::default()
        };
        let now = Counters {
            cpu: Duration::from_secs(18),
            memory: 7,
            read: 5000,
            written: 500,
            uptime: Duration::from_secs(60),
        };
        let load = compare(last, now, Duration::from_secs(2), 16);
        assert_eq!(load.cpu, 25.0);
        assert_eq!((load.read, load.written), (2000, 0));
        assert_eq!(load.memory, 7);
        // A clock that jumps must not show strange numbers.
        assert_eq!(compare(now, last, Duration::ZERO, 16).cpu, 0.0);
        assert_eq!(compare(last, now, Duration::ZERO, 1).cpu, 100.0);
    }

    #[test]
    fn a_vm_that_is_off_has_no_load() {
        let dir = tempfile::tempdir().unwrap();
        let vm = Vm::open(dir.path().into()).unwrap();
        fs::write(vm.disk(), [0; 300]).unwrap();
        // The number of a program that is not QEMU.
        fs::write(dir.path().join("qemu.pid"), std::process::id().to_string()).unwrap();
        for on in [false, true] {
            let stats = Monitor::default().measure(&vm, on);
            assert!(stats.load.is_none());
            assert_eq!(stats.disk, 300);
        }
    }

    #[cfg(windows)]
    #[test]
    fn measures_a_process() {
        let process = process::Process::open_any(std::process::id()).unwrap();
        let mut running = Running::new(process).unwrap();
        thread::sleep(Duration::from_millis(50));
        let load = running.load().unwrap();
        assert!(load.memory > 1 << 20 && load.memory < load.pc_memory);
        assert!(load.cpu <= 100.0);
        assert!(load.uptime > Duration::from_millis(40));
        assert!(load.uptime < Duration::from_secs(3600));
    }
}
