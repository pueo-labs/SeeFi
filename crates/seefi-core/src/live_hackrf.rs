//! Zero-dependency process-isolated receive-only `hackrf_sweep` live adapter.
//!
//! Enforces Issue #2 and ADR-2 invariants:
//! - Strictly receive-only (`hackrf_sweep` arguments only; zero transmit/firmware paths).
//! - Zero FFI / `libusb` / `libhackrf` coupling inside Rust.
//! - Bounded `sync_channel` backpressure: overflows, pipe stalls, and child disconnects
//!   emit explicit `AcquisitionGap` bands rather than silently dropping or smoothing data.
//! - RAII child-process drop guard prevents orphaned `hackrf_sweep` processes.
//! - Ephemeral in-memory session by default; zero raw I/Q ever crosses the adapter boundary.

use std::collections::BTreeMap;
use std::io::{BufRead, BufReader};
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, TrySendError};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use crate::error::CoreError;
use crate::hackrf_sweep::parse_csv_line_public;
use crate::provenance::{GainConfig, SourceKind};
use crate::spectrum::{AcquisitionGap, BinSample, GapReason, SpectrumTimeline, SweepRow};
use crate::units::{
    CalibrationState, FrequencyRange, Hz, MonotonicNs, TimestampPair, TimestampProvenance,
};

/// Validated receive-only `hackrf_sweep` command-line parameters.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HackRfSweepArgs {
    /// Start frequency in MHz (`0..=7100`).
    pub low_mhz: u32,
    /// End frequency in MHz (`low_mhz < high_mhz <= 7100`).
    pub high_mhz: u32,
    /// FFT bin width in Hz (`2_445..=5_000_000` per `hackrf_sweep.c`).
    pub bin_width_hz: u32,
    /// Explicit front-end gain configuration (logged alongside sweeps).
    pub gain: GainConfig,
    /// Optional HackRF serial suffix (`-d`).
    pub serial: Option<String>,
    /// Optional finite sweep limit (`-N`).
    pub sweep_limit: Option<u32>,
}

impl HackRfSweepArgs {
    /// Validate bounds and build safe receive-only argument strings for `hackrf_sweep`.
    pub fn to_argv(&self) -> Result<Vec<String>, CoreError> {
        if self.low_mhz >= self.high_mhz || self.high_mhz > 7_100 {
            return Err(CoreError::InvalidFrequencyRange {
                low_hz: u64::from(self.low_mhz) * 1_000_000,
                high_hz: u64::from(self.high_mhz) * 1_000_000,
            });
        }
        if !(2_445..=5_000_000).contains(&self.bin_width_hz) {
            return Err(CoreError::InvalidBinWidthHz(u64::from(self.bin_width_hz)));
        }
        if self.gain.lna_db > 40 || self.gain.vga_db > 62 {
            return Err(CoreError::Format(format!(
                "gain out of HackRF range: lna={} dB (max 40), vga={} dB (max 62)",
                self.gain.lna_db, self.gain.vga_db
            )));
        }
        let mut argv = vec![
            "-f".to_owned(),
            format!("{}:{}", self.low_mhz, self.high_mhz),
            "-w".to_owned(),
            self.bin_width_hz.to_string(),
            "-a".to_owned(),
            if self.gain.rf_amp_enabled { "1" } else { "0" }.to_owned(),
            "-l".to_owned(),
            self.gain.lna_db.to_string(),
            "-g".to_owned(),
            self.gain.vga_db.to_string(),
        ];
        if let Some(ref ser) = self.serial {
            let serial = ser.trim();
            if !serial.is_empty() {
                let safe = serial.len() <= 64 && serial.chars().all(|c| c.is_ascii_alphanumeric());
                if !safe {
                    return Err(CoreError::Format(format!(
                        "invalid HackRF serial '{serial}': use letters and digits only"
                    )));
                }
                argv.push("-d".to_owned());
                argv.push(serial.to_owned());
            }
        }
        if let Some(limit) = self.sweep_limit {
            argv.push("-N".to_owned());
            argv.push(limit.to_string());
        }
        Ok(argv)
    }
}

/// Live stream events produced by the process-isolated `hackrf_sweep` reader.
#[derive(Debug, Clone, PartialEq)]
pub enum LiveEvent {
    /// One assembled wideband sweep row tagged strictly `UncalibratedDbfsRel`.
    Sweep(SweepRow),
    /// Explicit unmeasured interval (stall, backpressure overflow, or disconnect).
    Gap(AcquisitionGap),
    /// Child process terminated (cleanly or unexpectedly).
    Ended {
        /// Process exit code if available.
        exit_code: Option<i32>,
        /// True when exit was abnormal (non-zero status or unexpected EOF).
        abnormal: bool,
    },
}

/// Runtime options controlling channel bounds and stall detection.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LiveSessionOptions {
    /// Maximum buffered events before explicit `GapReason::Backpressure` drops occur.
    pub channel_capacity: usize,
    /// Duration without a completed sweep before emitting `GapReason::StalledStream`.
    pub stall_timeout: Duration,
    /// Optional receiver gain configuration attached to live rows.
    pub gain: Option<GainConfig>,
}

impl Default for LiveSessionOptions {
    fn default() -> Self {
        Self {
            channel_capacity: 64,
            stall_timeout: Duration::from_secs(2),
            gain: None,
        }
    }
}

/// RAII handle owning a spawned receive-only subprocess and its bounded reader thread.
pub struct LiveSweepSession {
    child: Child,
    rx: Receiver<LiveEvent>,
    reader_thread: Option<JoinHandle<()>>,
    started: Instant,
    last_event_ns: u64,
    backpressure_drops: u64,
    disconnect_seen: bool,
}

impl LiveSweepSession {
    /// Spawn an arbitrary validated `Command` emitting `hackrf_sweep`-compatible CSV on stdout.
    pub fn spawn_command(mut cmd: Command, opts: LiveSessionOptions) -> Result<Self, CoreError> {
        cmd.stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        let mut child = cmd
            .spawn()
            .map_err(|e| CoreError::Io(format!("failed to spawn live sweep process: {e}")))?;
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| CoreError::Io("child process stdout pipe unavailable".to_owned()))?;

        let started = Instant::now();
        let (tx, rx) = mpsc::sync_channel::<LiveEvent>(opts.channel_capacity.max(1));
        let gain = opts.gain;

        let handle = thread::spawn(move || {
            let mut reader = BufReader::new(stdout);
            let mut line = String::new();
            let mut assembler = StreamingSweepAssembler::new(gain);
            let mut backpressure_gap_start_ns: Option<u64> = None;

            loop {
                line.clear();
                match reader.read_line(&mut line) {
                    Ok(0) => break, // EOF
                    Ok(_) => {
                        let now_ns = started.elapsed().as_nanos() as u64;
                        if let Some(row) = assembler.push_csv_line(&line, now_ns) {
                            if let Some(gap_start) = backpressure_gap_start_ns.take()
                                && now_ns > gap_start
                                && let Ok(gap) = AcquisitionGap::try_new(
                                    MonotonicNs::new(gap_start),
                                    MonotonicNs::new(now_ns),
                                    GapReason::Backpressure,
                                )
                            {
                                let _ = tx.try_send(LiveEvent::Gap(gap));
                            }
                            match tx.try_send(LiveEvent::Sweep(row)) {
                                Ok(()) => {}
                                Err(TrySendError::Full(_)) => {
                                    if backpressure_gap_start_ns.is_none() {
                                        backpressure_gap_start_ns = Some(now_ns);
                                    }
                                }
                                Err(TrySendError::Disconnected(_)) => return,
                            }
                        }
                    }
                    Err(_) => break,
                }
            }

            let end_ns = started.elapsed().as_nanos() as u64;
            if let Some(final_row) = assembler.flush(end_ns) {
                let _ = tx.try_send(LiveEvent::Sweep(final_row));
            }
            let _ = tx.try_send(LiveEvent::Ended {
                exit_code: None,
                abnormal: false,
            });
        });

        Ok(Self {
            child,
            rx,
            reader_thread: Some(handle),
            started,
            last_event_ns: 0,
            backpressure_drops: 0,
            disconnect_seen: false,
        })
    }

    /// Spawn stock vendor `hackrf_sweep` in strict receive-only mode.
    pub fn spawn_hackrf_sweep(
        binary: &str,
        args: &HackRfSweepArgs,
        mut opts: LiveSessionOptions,
    ) -> Result<Self, CoreError> {
        let argv = args.to_argv()?;
        opts.gain = Some(args.gain);
        let mut cmd = Command::new(binary);
        cmd.args(argv);
        Self::spawn_command(cmd, opts)
    }

    /// Non-blocking poll for the next live event (ideal for GUI event loops like `seefi-ui`).
    ///
    /// Returns `None` if no new event is queued yet; emits `GapReason::DeviceDisconnect`
    /// if the child process terminated abnormally.
    pub fn try_recv_event(&mut self) -> Option<LiveEvent> {
        match self.rx.try_recv() {
            Ok(LiveEvent::Ended { .. }) => {
                let exit_code = self.child.wait().ok().and_then(|s| s.code());
                let abnormal = exit_code != Some(0);
                if abnormal && !self.disconnect_seen {
                    self.disconnect_seen = true;
                    let now_ns =
                        (self.started.elapsed().as_nanos() as u64).max(self.last_event_ns + 1);
                    if let Ok(gap) = AcquisitionGap::try_new(
                        MonotonicNs::new(self.last_event_ns),
                        MonotonicNs::new(now_ns),
                        GapReason::DeviceDisconnect,
                    ) {
                        self.last_event_ns = now_ns;
                        return Some(LiveEvent::Gap(gap));
                    }
                }
                Some(LiveEvent::Ended {
                    exit_code,
                    abnormal,
                })
            }
            Ok(LiveEvent::Sweep(row)) => {
                self.last_event_ns = row.timestamp().monotonic.as_ns();
                Some(LiveEvent::Sweep(row))
            }
            Ok(LiveEvent::Gap(gap)) => {
                if gap.reason() == GapReason::Backpressure {
                    self.backpressure_drops = self.backpressure_drops.saturating_add(1);
                }
                self.last_event_ns = gap.end().as_ns();
                Some(LiveEvent::Gap(gap))
            }
            Err(mpsc::TryRecvError::Empty) => None,
            Err(mpsc::TryRecvError::Disconnected) => {
                let exit_code = self.child.wait().ok().and_then(|s| s.code());
                let abnormal = exit_code != Some(0);
                if abnormal && !self.disconnect_seen {
                    self.disconnect_seen = true;
                    let now_ns =
                        (self.started.elapsed().as_nanos() as u64).max(self.last_event_ns + 1);
                    if let Ok(gap) = AcquisitionGap::try_new(
                        MonotonicNs::new(self.last_event_ns),
                        MonotonicNs::new(now_ns),
                        GapReason::DeviceDisconnect,
                    ) {
                        self.last_event_ns = now_ns;
                        return Some(LiveEvent::Gap(gap));
                    }
                }
                Some(LiveEvent::Ended {
                    exit_code,
                    abnormal,
                })
            }
        }
    }

    /// Receive the next live event, emitting `GapReason::StalledStream` on timeout or
    /// `GapReason::DeviceDisconnect` if the child exited abnormally.
    pub fn recv_event(&mut self, timeout: Duration) -> LiveEvent {
        match self.rx.recv_timeout(timeout) {
            Ok(LiveEvent::Ended { .. }) => {
                // Stdout has already reached EOF; wait() reaps the child deterministically
                // across Linux, Windows, and macOS instead of racing with try_wait().
                let exit_code = self.child.wait().ok().and_then(|s| s.code());
                let abnormal = exit_code != Some(0);
                if abnormal && !self.disconnect_seen {
                    self.disconnect_seen = true;
                    let now_ns =
                        (self.started.elapsed().as_nanos() as u64).max(self.last_event_ns + 1);
                    if let Ok(gap) = AcquisitionGap::try_new(
                        MonotonicNs::new(self.last_event_ns),
                        MonotonicNs::new(now_ns),
                        GapReason::DeviceDisconnect,
                    ) {
                        self.last_event_ns = now_ns;
                        return LiveEvent::Gap(gap);
                    }
                }
                LiveEvent::Ended {
                    exit_code,
                    abnormal,
                }
            }
            Ok(LiveEvent::Sweep(row)) => {
                self.last_event_ns = row.timestamp().monotonic.as_ns();
                LiveEvent::Sweep(row)
            }
            Ok(LiveEvent::Gap(gap)) => {
                if gap.reason() == GapReason::Backpressure {
                    self.backpressure_drops = self.backpressure_drops.saturating_add(1);
                }
                self.last_event_ns = gap.end().as_ns();
                LiveEvent::Gap(gap)
            }
            Err(RecvTimeoutError::Timeout) => {
                let now_ns = (self.started.elapsed().as_nanos() as u64).max(self.last_event_ns + 1);
                let gap = AcquisitionGap::try_new(
                    MonotonicNs::new(self.last_event_ns),
                    MonotonicNs::new(now_ns),
                    GapReason::StalledStream,
                );
                self.last_event_ns = now_ns;
                match gap {
                    Ok(g) => LiveEvent::Gap(g),
                    Err(_) => LiveEvent::Ended {
                        exit_code: None,
                        abnormal: true,
                    },
                }
            }
            Err(RecvTimeoutError::Disconnected) => {
                let exit_code = self.child.wait().ok().and_then(|s| s.code());
                let abnormal = exit_code != Some(0);
                if abnormal && !self.disconnect_seen {
                    self.disconnect_seen = true;
                    let now_ns =
                        (self.started.elapsed().as_nanos() as u64).max(self.last_event_ns + 1);
                    if let Ok(gap) = AcquisitionGap::try_new(
                        MonotonicNs::new(self.last_event_ns),
                        MonotonicNs::new(now_ns),
                        GapReason::DeviceDisconnect,
                    ) {
                        self.last_event_ns = now_ns;
                        return LiveEvent::Gap(gap);
                    }
                }
                LiveEvent::Ended {
                    exit_code,
                    abnormal,
                }
            }
        }
    }

    /// Collect a bounded visible foreground live session into an ephemeral `SpectrumTimeline`.
    pub fn collect_bounded(
        mut self,
        max_sweeps: usize,
        stall_timeout: Duration,
        max_total_duration: Duration,
    ) -> Result<(SpectrumTimeline, LiveSessionSummary), CoreError> {
        let mut timeline = SpectrumTimeline::new(SourceKind::Live, CalibrationState::Uncalibrated);
        let mut summary = LiveSessionSummary::default();
        let deadline = Instant::now() + max_total_duration;

        while summary.sweeps_collected < max_sweeps && Instant::now() < deadline {
            let remaining = deadline.saturating_duration_since(Instant::now());
            let wait = stall_timeout.min(remaining).max(Duration::from_millis(10));
            match self.recv_event(wait) {
                LiveEvent::Sweep(row) => {
                    let _ = timeline.push_sweep(row)?;
                    summary.sweeps_collected += 1;
                }
                LiveEvent::Gap(gap) => {
                    match gap.reason() {
                        GapReason::StalledStream => summary.stall_gaps += 1,
                        GapReason::DeviceDisconnect => summary.disconnect_gaps += 1,
                        GapReason::Backpressure => summary.backpressure_gaps += 1,
                        _ => {}
                    }
                    timeline.push_gap(gap);
                }
                LiveEvent::Ended {
                    exit_code,
                    abnormal,
                } => {
                    summary.exit_code = exit_code;
                    summary.ended_abnormally = abnormal;
                    break;
                }
            }
        }
        Ok((timeline, summary))
    }
}

impl Drop for LiveSweepSession {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        if let Some(handle) = self.reader_thread.take() {
            let _ = handle.join();
        }
    }
}

/// Telemetry summary of one bounded foreground live capture session.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct LiveSessionSummary {
    /// Total wideband sweeps received.
    pub sweeps_collected: usize,
    /// Explicit stall gap bands inserted.
    pub stall_gaps: usize,
    /// Explicit disconnect gap bands inserted on abnormal exit.
    pub disconnect_gaps: usize,
    /// Explicit backpressure gap bands inserted on channel saturation.
    pub backpressure_gaps: usize,
    /// Child process exit status if terminated before sweep limit.
    pub exit_code: Option<i32>,
    /// True if child exited with non-zero status.
    pub ended_abnormally: bool,
}

/// Incremental streaming assembler for interleaved `hackrf_sweep` CSV quarter-bands.
struct StreamingSweepAssembler {
    gain: Option<GainConfig>,
    current: BTreeMap<u64, Vec<BinSample>>,
    global_low: u64,
    global_high: u64,
    ref_bin_width: u64,
}

impl StreamingSweepAssembler {
    const fn new(gain: Option<GainConfig>) -> Self {
        Self {
            gain,
            current: BTreeMap::new(),
            global_low: u64::MAX,
            global_high: 0,
            ref_bin_width: 0,
        }
    }

    fn push_csv_line(&mut self, line: &str, host_ns: u64) -> Option<SweepRow> {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            return None;
        }
        let parsed = parse_csv_line_public(trimmed)?;
        self.global_low = self.global_low.min(parsed.hz_low);
        self.global_high = self.global_high.max(parsed.hz_high);
        if self.ref_bin_width == 0 {
            self.ref_bin_width = parsed.bin_width_hz;
        }

        let emitted = if self.current.contains_key(&parsed.hz_low) {
            self.emit_current(host_ns)
        } else {
            None
        };
        self.current.insert(parsed.hz_low, parsed.bins);
        emitted
    }

    fn flush(&mut self, host_ns: u64) -> Option<SweepRow> {
        if self.current.is_empty() {
            None
        } else {
            self.emit_current(host_ns)
        }
    }

    fn emit_current(&mut self, host_ns: u64) -> Option<SweepRow> {
        let chunks = std::mem::take(&mut self.current);
        if chunks.is_empty() || self.ref_bin_width == 0 || self.global_low >= self.global_high {
            return None;
        }
        let span = self.global_high - self.global_low;
        let total_bins = ((span + self.ref_bin_width / 2) / self.ref_bin_width).max(1) as usize;
        let mut unified = vec![BinSample::Missing; total_bins];

        for (hz_low, bins) in chunks {
            let offset_hz = hz_low.saturating_sub(self.global_low);
            let start_idx = ((offset_hz + self.ref_bin_width / 2) / self.ref_bin_width) as usize;
            for (k, sample) in bins.into_iter().enumerate() {
                let idx = start_idx + k;
                if idx < unified.len() {
                    unified[idx] = sample;
                }
            }
        }

        let range =
            FrequencyRange::try_new(Hz::from_hz(self.global_low), Hz::from_hz(self.global_high))
                .ok()?;
        SweepRow::try_new(
            TimestampPair {
                monotonic: MonotonicNs::new(host_ns),
                wall_utc: None,
                provenance: TimestampProvenance::HostArrival,
            },
            range,
            Hz::from_hz(self.ref_bin_width),
            &CalibrationState::Uncalibrated,
            self.gain,
            unified,
        )
        .ok()
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::HackRfSweepArgs;
    use crate::provenance::GainConfig;

    #[test]
    fn receive_only_args_validate_bounds_and_never_emit_tx_flags() {
        let ok = HackRfSweepArgs {
            low_mhz: 2_400,
            high_mhz: 2_480,
            bin_width_hz: 500_000,
            gain: GainConfig {
                rf_amp_enabled: false,
                lna_db: 16,
                vga_db: 20,
            },
            serial: None,
            sweep_limit: Some(10),
        };
        let argv = ok.to_argv().unwrap();
        assert_eq!(argv[0], "-f");
        assert_eq!(argv[1], "2400:2480");
        assert!(!argv.iter().any(|a| a == "-t" || a == "-x"));

        // Reject out-of-range frequency & bin width.
        let bad_freq = HackRfSweepArgs {
            low_mhz: 2_500,
            high_mhz: 2_400,
            ..ok.clone()
        };
        assert!(bad_freq.to_argv().is_err());

        let bad_bin = HackRfSweepArgs {
            bin_width_hz: 500,
            ..ok.clone()
        };
        assert!(bad_bin.to_argv().is_err());

        let dashed = HackRfSweepArgs {
            serial: Some("-f 1:2".to_owned()),
            ..ok.clone()
        };
        assert!(dashed.to_argv().is_err());

        let named = HackRfSweepArgs {
            serial: Some(" abc123 ".to_owned()),
            ..ok
        };
        let argv = named.to_argv().unwrap();
        let serial_flag = argv.iter().position(|arg| arg == "-d").unwrap();
        assert_eq!(argv[serial_flag + 1], "abc123");
        assert!(!argv.iter().any(|arg| arg == "-t" || arg == "-x"));
    }
}
