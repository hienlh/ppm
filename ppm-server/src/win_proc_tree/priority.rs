//! Windows CPU, memory, and I/O priority reading and raising to normal
//! (`b22b8718:src/services/process-priority.ts`).
//!
//! A process started by a Windows Task Scheduler task at default priority 7 runs below normal
//! on CPU, at memory priority 2 (instead of 5), and at I/O priority Low (1 instead of 2).
//! Every child inherits those demoted priorities. Raising all three back to normal needs no
//! elevated privilege and only ever raises (higher priorities are left untouched).

pub(crate) const MEMORY_PRIORITY_NORMAL: u32 = 5;
pub(crate) const IO_PRIORITY_NORMAL: u32 = 2;

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct ProcessPriority {
    /// Priority class name, e.g. `"normal"`, `"below-normal"`.
    pub cpu: Option<String>,
    /// Memory priority, 1 (very low) to 5 (normal).
    pub memory: Option<u32>,
    /// I/O priority, 0 (very low) to 2 (normal); 3 is high.
    pub io: Option<u32>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct PriorityRaisePlan {
    pub cpu: bool,
    pub memory: bool,
    pub io: bool,
}

impl PriorityRaisePlan {
    pub(crate) fn is_empty(self) -> bool {
        !self.cpu && !self.memory && !self.io
    }
}

pub(crate) fn priority_class_name(cls: u32) -> String {
    match cls {
        0x0040 => "idle".into(),
        0x4000 => "below-normal".into(),
        0x0020 => "normal".into(),
        0x8000 => "above-normal".into(),
        0x0080 => "high".into(),
        0x0100 => "realtime".into(),
        other => format!("0x{other:x}"),
    }
}

/// What to change to bring `p` up to normal; empty when nothing is below normal.
pub(crate) fn priority_raise_plan(p: &ProcessPriority) -> PriorityRaisePlan {
    PriorityRaisePlan {
        cpu: matches!(p.cpu.as_deref(), Some("idle" | "below-normal")),
        memory: p.memory.is_some_and(|m| m < MEMORY_PRIORITY_NORMAL),
        io: p.io.is_some_and(|i| i < IO_PRIORITY_NORMAL),
    }
}

/// `"cpu=below-normal memory=2/5 io=1/2"`, for one log line.
pub(crate) fn describe_priority(p: &ProcessPriority) -> String {
    let cpu = p.cpu.as_deref().unwrap_or("?");
    let mem = p
        .memory
        .map(|v| v.to_string())
        .unwrap_or_else(|| "?".into());
    let io = p.io.map(|v| v.to_string()).unwrap_or_else(|| "?".into());
    format!("cpu={cpu} memory={mem}/{MEMORY_PRIORITY_NORMAL} io={io}/{IO_PRIORITY_NORMAL}")
}

#[cfg(windows)]
mod imp {
    use super::*;
    use std::ffi::c_void;

    const NORMAL_PRIORITY_CLASS: u32 = 0x20;
    /// `GetProcessInformation` / `SetProcessInformation` class `ProcessMemoryPriority`.
    const PROCESS_MEMORY_PRIORITY: i32 = 0;
    /// `NtQueryInformationProcess` / `NtSetInformationProcess` class `ProcessIoPriority`.
    const PROCESS_IO_PRIORITY: i32 = 33;
    /// `(HANDLE)-1`, the pseudo handle for the calling process.
    const CURRENT_PROCESS: *mut c_void = (-1isize) as *mut c_void;

    #[link(name = "kernel32")]
    extern "system" {
        fn GetPriorityClass(h_process: *mut c_void) -> u32;
        fn SetPriorityClass(h_process: *mut c_void, dw_priority_class: u32) -> i32;
        fn GetProcessInformation(
            h_process: *mut c_void,
            process_information_class: i32,
            process_information: *mut c_void,
            process_information_size: u32,
        ) -> i32;
        fn SetProcessInformation(
            h_process: *mut c_void,
            process_information_class: i32,
            process_information: *const c_void,
            process_information_size: u32,
        ) -> i32;
    }

    #[link(name = "ntdll")]
    extern "system" {
        fn NtQueryInformationProcess(
            process_handle: *mut c_void,
            process_information_class: i32,
            process_information: *mut c_void,
            process_information_length: u32,
            return_length: *mut u32,
        ) -> i32;
        fn NtSetInformationProcess(
            process_handle: *mut c_void,
            process_information_class: i32,
            process_information: *const c_void,
            process_information_length: u32,
        ) -> i32;
    }

    #[derive(Debug, Clone, PartialEq, Eq)]
    pub(crate) struct RaiseOutcome {
        pub before: ProcessPriority,
        pub after: ProcessPriority,
        pub changed: bool,
    }

    /// Reads this process's CPU, memory, and I/O priorities. Never fails or panics.
    pub(crate) fn read_process_priority() -> ProcessPriority {
        let mut out = ProcessPriority::default();
        let cls = unsafe { GetPriorityClass(CURRENT_PROCESS) };
        if cls != 0 {
            out.cpu = Some(priority_class_name(cls));
        }
        let mut mem: u32 = 0;
        let ok_mem = unsafe {
            GetProcessInformation(
                CURRENT_PROCESS,
                PROCESS_MEMORY_PRIORITY,
                (&mut mem as *mut u32).cast::<c_void>(),
                4,
            )
        };
        if ok_mem != 0 {
            out.memory = Some(mem);
        }
        let mut io: u32 = 0;
        let st_io = unsafe {
            NtQueryInformationProcess(
                CURRENT_PROCESS,
                PROCESS_IO_PRIORITY,
                (&mut io as *mut u32).cast::<c_void>(),
                4,
                std::ptr::null_mut(),
            )
        };
        if st_io == 0 {
            out.io = Some(io);
        }
        out
    }

    /// Raises any of CPU/memory/I/O priority that is below normal back to normal.
    pub(crate) fn raise_to_normal_priority() -> RaiseOutcome {
        let before = read_process_priority();
        let plan = priority_raise_plan(&before);
        if plan.is_empty() {
            return RaiseOutcome {
                after: before.clone(),
                before,
                changed: false,
            };
        }
        if plan.cpu {
            unsafe {
                SetPriorityClass(CURRENT_PROCESS, NORMAL_PRIORITY_CLASS);
            }
        }
        if plan.memory {
            let mem = MEMORY_PRIORITY_NORMAL;
            unsafe {
                SetProcessInformation(
                    CURRENT_PROCESS,
                    PROCESS_MEMORY_PRIORITY,
                    (&mem as *const u32).cast::<c_void>(),
                    4,
                );
            }
        }
        if plan.io {
            let io = IO_PRIORITY_NORMAL;
            unsafe {
                NtSetInformationProcess(
                    CURRENT_PROCESS,
                    PROCESS_IO_PRIORITY,
                    (&io as *const u32).cast::<c_void>(),
                    4,
                );
            }
        }
        RaiseOutcome {
            before,
            after: read_process_priority(),
            changed: true,
        }
    }

    /// Raises to normal and logs a warning only when something was below normal.
    pub(crate) fn log_priority_raise(role: &str) {
        let outcome = raise_to_normal_priority();
        if !outcome.changed {
            return;
        }
        eprintln!(
            "[priority] {role} started below normal priority ({}), raised to {}",
            describe_priority(&outcome.before),
            describe_priority(&outcome.after),
        );
    }

    #[cfg(test)]
    pub(crate) fn demote_for_test() {
        let mem: u32 = 2;
        let io: u32 = 1;
        unsafe {
            SetPriorityClass(CURRENT_PROCESS, 0x4000);
            SetProcessInformation(
                CURRENT_PROCESS,
                PROCESS_MEMORY_PRIORITY,
                (&mem as *const u32).cast::<c_void>(),
                4,
            );
            NtSetInformationProcess(
                CURRENT_PROCESS,
                PROCESS_IO_PRIORITY,
                (&io as *const u32).cast::<c_void>(),
                4,
            );
        }
    }
}

#[cfg(windows)]
pub(crate) use imp::log_priority_raise;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn priority_raise_plan_only_raises_below_normal_and_never_lowers() {
        assert_eq!(
            priority_raise_plan(&ProcessPriority {
                cpu: Some("below-normal".into()),
                memory: Some(2),
                io: Some(1),
            }),
            PriorityRaisePlan {
                cpu: true,
                memory: true,
                io: true,
            }
        );
        assert_eq!(
            priority_raise_plan(&ProcessPriority {
                cpu: Some("idle".into()),
                memory: Some(5),
                io: Some(2),
            }),
            PriorityRaisePlan {
                cpu: true,
                memory: false,
                io: false,
            }
        );
        // Higher priorities are left alone.
        assert!(priority_raise_plan(&ProcessPriority {
            cpu: Some("high".into()),
            memory: Some(5),
            io: Some(3),
        })
        .is_empty());
        assert!(priority_raise_plan(&ProcessPriority {
            cpu: Some("above-normal".into()),
            memory: None,
            io: None,
        })
        .is_empty());
        // Missing readings do nothing.
        assert!(priority_raise_plan(&ProcessPriority::default()).is_empty());
    }

    #[test]
    fn describe_priority_and_class_names_match_ts_oracle() {
        assert_eq!(
            describe_priority(&ProcessPriority {
                cpu: Some("below-normal".into()),
                memory: Some(2),
                io: Some(1),
            }),
            "cpu=below-normal memory=2/5 io=1/2"
        );
        assert_eq!(
            describe_priority(&ProcessPriority::default()),
            "cpu=? memory=?/5 io=?/2"
        );
        assert_eq!(priority_class_name(0x40), "idle");
        assert_eq!(priority_class_name(0x4000), "below-normal");
        assert_eq!(priority_class_name(0x20), "normal");
        assert_eq!(priority_class_name(0x8000), "above-normal");
        assert_eq!(priority_class_name(0x80), "high");
        assert_eq!(priority_class_name(0x100), "realtime");
        assert_eq!(priority_class_name(0x1234), "0x1234");
    }

    #[cfg(windows)]
    #[test]
    fn windows_demoted_process_raises_all_three_priorities_back_to_normal() {
        imp::demote_for_test();
        let demoted = imp::read_process_priority();
        assert_eq!(
            demoted,
            ProcessPriority {
                cpu: Some("below-normal".into()),
                memory: Some(2),
                io: Some(1),
            }
        );
        let raised = imp::raise_to_normal_priority();
        assert!(raised.changed);
        assert_eq!(raised.before, demoted);
        assert_eq!(
            raised.after,
            ProcessPriority {
                cpu: Some("normal".into()),
                memory: Some(5),
                io: Some(2),
            }
        );
        assert!(!imp::raise_to_normal_priority().changed);
    }
}
