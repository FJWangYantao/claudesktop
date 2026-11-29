//! 并发压测的主线程时间线。采样保留在内存，退出时统一写出。

#[cfg(feature = "parallel-trace")]
use std::{
    cell::RefCell,
    io::{BufWriter, Write},
    path::PathBuf,
    sync::OnceLock,
    time::{Instant, SystemTime, UNIX_EPOCH},
};

#[cfg(feature = "parallel-trace")]
struct Trace {
    path: PathBuf,
    origin: Instant,
    epoch_us: u64,
    input_probes: bool,
}

#[cfg(feature = "parallel-trace")]
static TRACE: OnceLock<Trace> = OnceLock::new();

#[cfg(feature = "parallel-trace")]
#[derive(serde::Serialize)]
struct Entry {
    phase: &'static str,
    detail: &'static str,
    probe: Option<u32>,
    start_us: u64,
    end_us: u64,
}

#[cfg(feature = "parallel-trace")]
#[derive(Default, serde::Serialize)]
struct Timeline {
    entries: Vec<Entry>,
    dropped: usize,
    #[serde(skip)]
    last_input: u32,
    #[serde(skip)]
    pending_input: Vec<(u32, Stamp)>,
}

#[cfg(feature = "parallel-trace")]
thread_local! {
    static TIMELINE: RefCell<Timeline> = RefCell::default();
}

#[cfg(feature = "parallel-trace")]
pub(crate) fn init(path: PathBuf, input_probes: bool) {
    let origin = Instant::now();
    let epoch_us = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_micros();
    let _ = TRACE.set(Trace { path, origin, epoch_us: epoch_us as u64, input_probes });
}

pub(crate) fn event_budget(default: std::time::Duration) -> std::time::Duration {
    #[cfg(feature = "parallel-trace")]
    if let Some(ms) =
        std::env::var("CLAUDESKTOP_EVENT_BUDGET_MS").ok().and_then(|ms| ms.parse().ok())
    {
        return std::time::Duration::from_millis(ms);
    }
    default
}

/// 压测驱动用 WM_CHAR 输入一组递增的私用区字符，避开补全触发词。
#[cfg(feature = "parallel-trace")]
pub(crate) fn input_changed(value: impl FnOnce() -> gpui_kit::SharedString) -> bool {
    if !TRACE.get().is_some_and(|trace| trace.input_probes) {
        return false;
    }
    let Some(probe) = value()
        .chars()
        .last()
        .map(u32::from)
        .and_then(|code| code.checked_sub(0xe100))
        .filter(|&id| (1..=255).contains(&id))
    else {
        return false;
    };
    TIMELINE.with_borrow_mut(|timeline| {
        if probe <= timeline.last_input {
            return false;
        }
        timeline.last_input = probe;
        let schedule = timeline.pending_input.is_empty();
        timeline.pending_input.push((probe, Stamp::now()));
        schedule
    })
}

#[cfg(feature = "parallel-trace")]
pub(crate) fn input_drawn() {
    let drawn = Stamp::now();
    let pending = TIMELINE.with_borrow_mut(|timeline| std::mem::take(&mut timeline.pending_input));
    for (probe, accepted) in pending {
        accepted.record_until(drawn, "input_paint", "", Some(probe));
    }
}

#[cfg(feature = "parallel-trace")]
pub(crate) fn flush() {
    let Some(trace) = TRACE.get() else { return };
    let result = std::fs::File::create(&trace.path).and_then(|file| {
        let mut writer = BufWriter::new(file);
        TIMELINE.with_borrow(|timeline| serde_json::to_writer(&mut writer, timeline))?;
        writer.flush()
    });
    if let Err(err) = result {
        eprintln!("[parallel_trace] 写出时间线失败：{err}");
    }
}

#[derive(Clone, Copy, Default)]
pub(crate) struct Stamp {
    #[cfg(feature = "parallel-trace")]
    at: Option<Instant>,
}

impl Stamp {
    #[inline]
    pub(crate) fn now() -> Self {
        Self {
            #[cfg(feature = "parallel-trace")]
            at: TRACE.get().map(|_| Instant::now()),
        }
    }

    #[inline]
    #[cfg(feature = "parallel-trace")]
    pub(crate) fn record(self, phase: &'static str, detail: &'static str) {
        self.record_probe(phase, detail, None);
    }

    #[inline]
    #[cfg(feature = "parallel-trace")]
    fn record_probe(self, phase: &'static str, detail: &'static str, probe: Option<u32>) {
        self.record_until(Self::now(), phase, detail, probe);
    }

    #[inline]
    #[cfg(feature = "parallel-trace")]
    fn record_until(
        self,
        end: Self,
        phase: &'static str,
        detail: &'static str,
        probe: Option<u32>,
    ) {
        if let (Some(trace), Some(start), Some(end)) = (TRACE.get(), self.at, end.at) {
            let clock =
                |at: Instant| trace.epoch_us + at.duration_since(trace.origin).as_micros() as u64;
            TIMELINE.with_borrow_mut(|timeline| {
                const MAX_ENTRIES: usize = 262_144;
                if timeline.entries.len() < MAX_ENTRIES {
                    timeline.entries.push(Entry {
                        phase,
                        detail,
                        probe,
                        start_us: clock(start),
                        end_us: clock(end),
                    });
                } else {
                    timeline.dropped += 1;
                }
            });
        }
    }
}

pub(crate) struct Span {
    #[cfg(feature = "parallel-trace")]
    start: Stamp,
    #[cfg(feature = "parallel-trace")]
    phase: &'static str,
    #[cfg(feature = "parallel-trace")]
    detail: &'static str,
    #[cfg(feature = "parallel-trace")]
    probe: Option<u32>,
}

impl Span {
    fn new(
        _start: Stamp,
        _phase: &'static str,
        _detail: &'static str,
        _probe: Option<u32>,
    ) -> Self {
        Self {
            #[cfg(feature = "parallel-trace")]
            start: _start,
            #[cfg(feature = "parallel-trace")]
            phase: _phase,
            #[cfg(feature = "parallel-trace")]
            detail: _detail,
            #[cfg(feature = "parallel-trace")]
            probe: _probe,
        }
    }
}

#[cfg(feature = "parallel-trace")]
impl Drop for Span {
    fn drop(&mut self) {
        self.start.record_probe(self.phase, self.detail, self.probe);
    }
}

#[inline]
pub(crate) fn span(phase: &'static str, detail: &'static str) -> Span {
    Span::new(Stamp::now(), phase, detail, None)
}

#[inline]
pub(crate) fn measure<T>(phase: &'static str, f: impl FnOnce() -> T) -> T {
    let _span = span(phase, "");
    f()
}

/// 探针从 socket 接收到主线程执行的同一条请求。只有压测驱动带来编号。
#[derive(Default)]
pub(crate) struct ControlProbe {
    #[cfg(feature = "parallel-trace")]
    stamps: Option<(u32, Stamp, Stamp)>,
}

impl ControlProbe {
    #[cfg(feature = "parallel-trace")]
    pub(crate) fn new(accepted: Stamp, id: Option<&str>) -> Self {
        Self { stamps: accepted.at.and_then(|_| Some((id?.parse().ok()?, accepted, Stamp::now()))) }
    }

    pub(crate) fn begin(&self) -> Span {
        #[cfg(feature = "parallel-trace")]
        if let Some((probe, accepted, enqueued)) = self.stamps {
            let started = Stamp::now();
            accepted.record_until(enqueued, "control_receive", "", Some(probe));
            enqueued.record_until(started, "control_queue", "", Some(probe));
            return Span::new(started, "control_handle", "", Some(probe));
        }
        Span::new(Stamp::default(), "", "", None)
    }
}
