// Copyright (c) 2026 Parsa Bagheri
//
// This software is released under the Apache-2.0 License.

//! What the pools need from the operating system: how many cores of each kind
//! the machine has, and how to tell the scheduler what a thread is for.

/// The machine's cores.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Cores {
    /// Logical cores, as the standard library counts them.
    pub logical: usize,
    /// Performance cores; every core on a machine without core kinds.
    pub performance: usize,
    /// Efficiency cores; 0 on a machine without core kinds.
    pub efficiency: usize,
}

impl Cores {
    pub(crate) fn detect() -> Self {
        let logical = std::thread::available_parallelism().map_or(1, usize::from);
        #[cfg(target_vendor = "apple")]
        {
            // Apple silicon numbers its core kinds from the fastest:
            // perflevel0 is the performance cores, perflevel1 the efficiency ones.
            if let Some(performance) = sysctl_usize(c"hw.perflevel0.physicalcpu") {
                return Self {
                    logical,
                    performance,
                    efficiency: sysctl_usize(c"hw.perflevel1.physicalcpu").unwrap_or(0),
                };
            }
        }
        Self {
            logical,
            performance: logical,
            efficiency: 0,
        }
    }
}

#[cfg(target_vendor = "apple")]
fn sysctl_usize(name: &std::ffi::CStr) -> Option<usize> {
    let mut value: libc::c_int = 0;
    let mut size = std::mem::size_of::<libc::c_int>();
    // SAFETY: `name` is NUL-terminated; `value` and `size` describe a writable
    // c_int; no new value is set.
    let status = unsafe {
        libc::sysctlbyname(
            name.as_ptr(),
            (&mut value as *mut libc::c_int).cast(),
            &mut size,
            std::ptr::null_mut(),
            0,
        )
    };
    (status == 0 && value > 0).then_some(value as usize)
}

/// What a thread is for: the pools' threads, and the engine's own threads
/// (the video writer's, say) through [`set_current_thread_priority`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Priority {
    /// Work the current frame waits for.
    Frame,
    /// Work that may take several frames.
    Background,
}

/// Tells the scheduler what the calling thread is for. On macOS that is its
/// quality-of-service class (user-interactive for [`Priority::Frame`], utility
/// for [`Priority::Background`]); elsewhere it does nothing yet.
pub fn set_current_thread_priority(priority: Priority) {
    #[cfg(target_vendor = "apple")]
    {
        let class = match priority {
            Priority::Frame => libc::qos_class_t::QOS_CLASS_USER_INTERACTIVE,
            Priority::Background => libc::qos_class_t::QOS_CLASS_UTILITY,
        };
        // SAFETY: sets the calling thread's own class; no pointers involved. A
        // failure leaves the thread at its default class, which is harmless.
        unsafe {
            libc::pthread_set_qos_class_self_np(class, 0);
        }
    }
    #[cfg(not(target_vendor = "apple"))]
    let _ = priority;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_core_counts_add_up() {
        let c = Cores::detect();
        assert!(c.logical >= 1 && c.performance >= 1);
        assert!(c.performance + c.efficiency <= c.logical.max(c.performance));
    }

    #[cfg(target_vendor = "apple")]
    #[test]
    fn a_pool_thread_gets_its_class() {
        let class_of_a_thread_with = |priority| {
            std::thread::spawn(move || {
                set_current_thread_priority(priority);
                let mut class = libc::qos_class_t::QOS_CLASS_UNSPECIFIED;
                let mut relative = 0;
                // SAFETY: both out-pointers are valid for the call.
                unsafe {
                    libc::pthread_get_qos_class_np(libc::pthread_self(), &mut class, &mut relative);
                }
                class as u32
            })
            .join()
            .unwrap()
        };
        assert_eq!(
            class_of_a_thread_with(Priority::Frame),
            libc::qos_class_t::QOS_CLASS_USER_INTERACTIVE as u32
        );
        assert_eq!(
            class_of_a_thread_with(Priority::Background),
            libc::qos_class_t::QOS_CLASS_UTILITY as u32
        );
    }
}
