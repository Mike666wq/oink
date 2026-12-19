//! PipeWire CLI adapters. Only PCM crosses the child pipes. Routing, codecs,
//! gain, jitter buffering and mixing stay in the shared source and sink.
use crate::{CaptureInfo, OutputDevice, playback::NativeRender, source};
use serde_json::Value;
use std::{
    io::{Read, Write},
    process::{Child, Command, Stdio},
    sync::{Arc, Mutex},
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

pub(super) const RATE: u32 = 48_000;
const FRAMES: usize = 128;

fn parse_devices(objects: &[Value], class: &str, default_key: &str) -> Vec<OutputDevice> {
    let default = objects
        .iter()
        .filter(|obj| obj["props"]["metadata.name"] == "default")
        .filter_map(|obj| obj["metadata"].as_array())
        .flatten()
        .find(|entry| entry["subject"] == 0 && entry["key"] == default_key)
        .and_then(|entry| {
            let value = &entry["value"];
            let decoded = value.as_str().and_then(|s| serde_json::from_str::<Value>(s).ok());
            decoded.as_ref().unwrap_or(value)["name"].as_str().map(str::to_owned)
        });
    objects
        .iter()
        .filter(|obj| obj["type"] == "PipeWire:Interface:Node")
        .map(|obj| &obj["info"]["props"])
        .filter(|props| props["media.class"] == class)
        .filter_map(|props| {
            let node = props["node.name"].as_str().filter(|s| !s.is_empty())?;
            let id = format!("pipewire:{node}");
            crate::validate_receive_output(Some(&id)).ok()?;
            let name = props["node.description"]
                .as_str()
                .or_else(|| props["node.nick"].as_str())
                .unwrap_or(node);
            Some(OutputDevice {
                id,
                name: name.to_owned(),
                is_default: default.as_deref() == Some(node),
            })
        })
        .collect()
}

fn parse_outputs(objects: &[Value]) -> Vec<OutputDevice> {
    parse_devices(objects, "Audio/Sink", "default.audio.sink")
}

pub(super) fn outputs() -> Result<Vec<OutputDevice>, String> {
    let mut devices = all_outputs()?;
    devices.retain(|device| !device.id.ends_with(crate::microphone::MAC_FEED_UID));
    Ok(devices)
}

fn all_outputs() -> Result<Vec<OutputDevice>, String> {
    let dump = Command::new("pw-dump").output().map_err(|e| format!("pw-dump: {e}"))?;
    if !dump.status.success() {
        return Err(format!("pw-dump: {}", String::from_utf8_lossy(&dump.stderr).trim()));
    }
    let objects: Vec<Value> = serde_json::from_slice(&dump.stdout).map_err(|e| format!("pw-dump: {e}"))?;
    Ok(parse_outputs(&objects))
}

#[derive(Debug)]
enum Mode {
    Monitor,
    Microphone,
    Playback,
}

#[derive(Debug)]
struct Stream {
    child: Child,
    worker: Option<JoinHandle<()>>,
}

impl Stream {
    fn start(
        device: &OutputDevice,
        mode: Mode,
        frames: usize,
        worker: impl FnOnce(Option<std::process::ChildStdout>, Option<std::process::ChildStdin>) + Send + 'static,
    ) -> Result<Self, String> {
        let target = device.id.strip_prefix("pipewire:").ok_or("invalid PipeWire sink")?;
        // Never fall back to another endpoint (especially a microphone) on unplug.
        let record = !matches!(mode, Mode::Playback);
        let props = if matches!(mode, Mode::Monitor) {
            r#"{"stream.capture.sink":true,"node.dont-fallback":true,"node.dont-reconnect":true}"#
        } else {
            r#"{"node.dont-fallback":true,"node.dont-reconnect":true}"#
        };
        let mut child = Command::new("pw-cat")
            .arg(if record { "--record" } else { "--playback" })
            .args(["--rate", "48000", "--channels", "2", "--format", "f32"])
            .args([
                "--latency",
                &frames.to_string(),
                "--target",
                target,
                "--properties",
                props,
                "-",
            ])
            .stdin(if record { Stdio::null() } else { Stdio::piped() })
            .stdout(if record { Stdio::piped() } else { Stdio::null() })
            .spawn()
            .map_err(|e| format!("pw-cat: {e}"))?;
        let stdout = child.stdout.take();
        let stdin = child.stdin.take();
        let mut stream = Self { child, worker: None };
        stream.worker = Some(
            thread::Builder::new()
                .name(if record { "pw-capture" } else { "pw-playback" }.into())
                .spawn(move || worker(stdout, stdin))
                .map_err(|e| e.to_string())?,
        );
        Ok(stream)
    }

    fn stop(&mut self) -> bool {
        // Close the other end before joining so a blocked read/write wakes up.
        let _ = self.child.kill();
        let reaped = self.child.wait().is_ok();
        self.worker.take().is_none_or(|w| w.join().is_ok()) && reaped
    }
}
impl Drop for Stream {
    fn drop(&mut self) {
        self.stop();
    }
}

#[derive(Debug)]
pub struct Capture {
    stream: Stream,
    error: Arc<Mutex<Option<String>>>,
    device: OutputDevice,
}
impl Capture {
    pub fn start_encoded(encoder: source::Encoder) -> Result<Self, String> {
        let device = outputs()?
            .into_iter()
            .find(|d| d.is_default)
            .ok_or("no default PipeWire sink")?;
        Self::start(device, Mode::Monitor, encoder)
    }
    fn start(device: OutputDevice, mode: Mode, mut encoder: source::Encoder) -> Result<Self, String> {
        if encoder.config().sample_rate != RATE {
            return Err("PipeWire monitor requires a 48 kHz encoder".into());
        }
        let error = Arc::new(Mutex::new(None));
        let failed = error.clone();
        let stream = Stream::start(&device, mode, FRAMES, move |output, _| {
            let Some(mut output) = output else { return };
            let mut bytes = [0; FRAMES * 8];
            loop {
                if let Err(e) = output.read_exact(&mut bytes) {
                    *failed.lock().unwrap_or_else(|e| e.into_inner()) = Some(format!("pw-cat capture: {e}"));
                    break;
                }
                let now = Instant::now();
                let samples = bytes.as_chunks::<4>().0;
                let mut pcm = [0.0; FRAMES * 2];
                for (sample, raw) in pcm.iter_mut().zip(samples) {
                    *sample = f32::from_ne_bytes(*raw);
                }
                encoder.supply(
                    &pcm,
                    source::Stamp {
                        first_sample_at: None,
                        callback_at: None,
                        delivered_at: now,
                        source_frame_position: None,
                        discontinuity: false,
                    },
                );
            }
        })?;
        Ok(Self { stream, error, device })
    }
    pub fn info(&self) -> CaptureInfo {
        CaptureInfo {
            backend: "pipewire_sink_monitor".into(),
            diagnostics: serde_json::json!({"sink": self.device.id}),
            requested_buffer_frames: Some(FRAMES as u32),
            sample_rate: RATE,
            timestamp_source: "unavailable".into(),
            ..Default::default()
        }
    }
    pub fn finish(&mut self) -> Option<String> {
        (!self.stream.stop()).then(|| "PipeWire capture shutdown failed".into())
    }
    pub fn error(&self) -> Option<String> {
        self.error.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }
    pub fn source_muted(&self) -> bool {
        false
    }
}

#[derive(Clone, Copy)]
pub(crate) struct NativeOutputTiming {
    pub period_frames: u32,
    pub native_gap_frames: Option<u64>,
    pub callback_at: Instant,
    pub playback_at: Option<Instant>,
    pub sample_rate: u32,
    pub channels: u16,
    pub padding_frames: u32,
    pub buffer_frames: u32,
}
#[derive(serde::Serialize)]
pub(super) struct NativeOutputInfo {
    pub sample_rate: u32,
    pub channels: u16,
    backend: &'static str,
}
pub(super) struct NativePlayback(Stream);
impl NativePlayback {
    pub fn start(
        id: &str,
        requested: Option<u32>,
        mut render: Box<dyn NativeRender>,
        mut failed: Box<dyn FnMut(String) + Send>,
    ) -> Result<Self, String> {
        let device = all_outputs()?
            .into_iter()
            .find(|d| d.id == id)
            .ok_or("PipeWire sink unavailable")?;
        let frames = requested.unwrap_or(FRAMES as u32).clamp(64, 1024) as usize;
        Stream::start(&device, Mode::Playback, frames, move |_, input| {
            let Some(mut input) = input else { return };
            let mut pcm = vec![0.0; frames * 2];
            let mut bytes = vec![0; frames * 8];
            let period = Duration::from_secs_f64(frames as f64 / f64::from(RATE));
            let mut next = Instant::now();
            loop {
                let now = Instant::now();
                render.fill(
                    &mut pcm,
                    NativeOutputTiming {
                        period_frames: frames as u32,
                        native_gap_frames: None,
                        callback_at: now,
                        playback_at: None,
                        sample_rate: RATE,
                        channels: 2,
                        padding_frames: 0,
                        buffer_frames: frames as u32,
                    },
                );
                for (sample, raw) in pcm.iter().zip(bytes.chunks_exact_mut(4)) {
                    raw.copy_from_slice(&sample.to_ne_bytes());
                }
                if let Err(e) = input.write_all(&bytes) {
                    failed(format!("pw-cat playback: {e}"));
                    break;
                }
                render.complete(now.elapsed());
                // Pace the producer so an empty OS pipe cannot pull hundreds of
                // milliseconds of silence before the first packet arrives.
                next = (next + period).max(now);
                thread::sleep(next.saturating_duration_since(Instant::now()));
            }
        })
        .map(Self)
    }
    pub fn info(&self) -> NativeOutputInfo {
        NativeOutputInfo {
            sample_rate: RATE,
            channels: 2,
            backend: "pipewire",
        }
    }
    pub fn shutdown(&mut self) -> bool {
        self.0.stop()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn hotplug_and_microphone_demand_follow_graph_changes() {
        let mut graph = Graph::default();
        let first = graph.update(vec![
            json!({"id": 4, "type": "PipeWire:Interface:Node", "info": {"props": {
                "node.name": crate::microphone::MAC_INPUT_UID, "media.class": "Audio/Source"
            }}}),
            json!({"id": 5, "type": "PipeWire:Interface:Node", "info": {"props": {
                "node.name": "recorder", "media.class": "Stream/Input/Audio"
            }}}),
        ]);
        assert_eq!(first.inputs.len(), 1);
        assert!(first.consumers.is_empty());
        let link = |state: &str| {
            json!({"id": 6, "type": "PipeWire:Interface:Link", "info": {
                "state": state, "output-node-id": 4, "input-node-id": 5
            }})
        };
        assert!(graph.update(vec![link("paused")]).consumers.is_empty());
        assert_eq!(graph.update(vec![link("active")]).consumers, vec![5]);
        assert!(graph.update(vec![json!({"id": 6, "info": null})]).consumers.is_empty());
        assert!(graph.update(vec![json!({"id": 4, "info": null})]).inputs.is_empty());
    }

    #[test]
    fn selects_sink_by_metadata_and_excludes_microphones() {
        for default in [json!({"name": "speaker"}), json!(r#"{"name":"speaker"}"#)] {
            let objects = [
                json!({"type": "PipeWire:Interface:Node", "info": {"props": {
                    "node.name": "mic", "media.class": "Audio/Source"
                }}}),
                json!({"type": "PipeWire:Interface:Node", "info": {"props": {
                    "node.name": "headphones", "media.class": "Audio/Sink"
                }}}),
                json!({"type": "PipeWire:Interface:Node", "info": {"props": {
                    "node.name": "speaker", "node.description": "USB Speaker", "media.class": "Audio/Sink"
                }}}),
                json!({"props": {"metadata.name": "default"}, "metadata": [
                    {"subject": 0, "key": "default.audio.sink", "value": default}
                ]}),
            ];
            let outputs = parse_outputs(&objects);
            assert_eq!(outputs.len(), 2);
            assert!(!outputs[0].is_default);
            assert_eq!(outputs[1].id, "pipewire:speaker");
            assert_eq!(outputs[1].name, "USB Speaker");
            assert!(outputs[1].is_default);
            assert!(parse_outputs(&objects[..3]).iter().all(|d| !d.is_default));
        }
    }
}

// pw-dump emits one JSON array per change with --monitor. Keep endpoint
// metadata off the audio control thread and ignore unrelated stream churn.
#[derive(Clone, Default, PartialEq, Eq)]
struct Devices {
    outputs: Vec<OutputDevice>,
    inputs: Vec<OutputDevice>,
    consumers: Vec<u64>,
    epoch: u64,
}
static DEVICES: std::sync::LazyLock<Mutex<Devices>> = std::sync::LazyLock::new(Default::default);

fn devices() -> std::sync::MutexGuard<'static, Devices> {
    DEVICES.lock().unwrap_or_else(|e| e.into_inner())
}

#[derive(Default)]
struct Graph {
    objects: std::collections::BTreeMap<u64, Value>,
}
impl Graph {
    fn update(&mut self, batch: Vec<Value>) -> Devices {
        for mut obj in batch {
            let Some(id) = obj["id"].as_u64() else { continue };
            if obj.get("info").is_some_and(Value::is_null) {
                self.objects.remove(&id);
                continue;
            }
            match obj["type"].as_str() {
                Some("PipeWire:Interface:Node" | "PipeWire:Interface:Link" | "PipeWire:Interface:Metadata") => {
                    // Format/routing capabilities can be large, and are not
                    // needed to identify endpoints or active client links.
                    if let Some(info) = obj.get_mut("info").and_then(Value::as_object_mut) {
                        info.remove("params");
                    }
                    self.objects.insert(id, obj);
                }
                _ => {}
            }
        }
        let objects: Vec<_> = self.objects.values().cloned().collect();
        let outputs = parse_outputs(&objects);
        let inputs = parse_devices(&objects, "Audio/Source", "default.audio.source");
        let virtual_id = objects
            .iter()
            .find(|obj| {
                obj["info"]["props"]["node.name"] == crate::microphone::MAC_INPUT_UID
                    && obj["info"]["props"]["media.class"] == "Audio/Source"
            })
            .and_then(|obj| obj["id"].as_u64());
        let mut consumers = Vec::new();
        if let Some(source) = virtual_id {
            for link in objects.iter().filter(|obj| obj["type"] == "PipeWire:Interface:Link") {
                let info = &link["info"];
                if info["output-node-id"] == source
                    && info["state"] == "active"
                    && let Some(node) = info["input-node-id"].as_u64()
                    && let Some(target) = self.objects.get(&node)
                    && target["info"]["props"]["media.class"] == "Stream/Input/Audio"
                {
                    consumers.push(node);
                }
            }
        }
        consumers.sort_unstable();
        consumers.dedup();
        Devices {
            outputs,
            inputs,
            consumers,
            epoch: 0,
        }
    }
}

fn publish(mut next: Devices) {
    let mut current = devices();
    next.epoch = current
        .epoch
        .wrapping_add(u64::from(next.consumers != current.consumers));
    if *current != next {
        *current = next;
        drop(current);
        crate::device_notifications::invalidate();
    }
}

fn observe() -> Result<(), String> {
    let mut child = Command::new("pw-dump")
        .arg("--monitor")
        .stdout(Stdio::piped())
        .spawn()
        .map_err(|e| e.to_string())?;
    let mut graph = Graph::default();
    if let Some(output) = child.stdout.take() {
        let batches = serde_json::Deserializer::from_reader(std::io::BufReader::new(output)).into_iter::<Vec<Value>>();
        for batch in batches {
            let Ok(batch) = batch else { break };
            publish(graph.update(batch));
        }
    }
    let _ = child.kill();
    let _ = child.wait();
    publish(Devices::default());
    Ok(())
}

pub(super) fn start_monitor() {
    static START: std::sync::Once = std::sync::Once::new();
    START.call_once(|| {
        let _ = thread::Builder::new().name("pipewire-devices".into()).spawn(|| {
            loop {
                if let Err(error) = observe() {
                    tracing::warn!(%error, "PipeWire device monitor unavailable");
                    break;
                }
                // A session service restart disconnects the observer. Reconnect
                // after a delay, never run periodic endpoint scans.
                thread::sleep(Duration::from_secs(3));
            }
        });
    });
}
impl Capture {
    pub fn current_default_output_id() -> Option<String> {
        devices().outputs.iter().find(|d| d.is_default).map(|d| d.id.clone())
    }
}

pub(crate) mod microphone {
    use super::{Mode, devices, source, start_monitor};
    use crate::microphone::{
        Demand, InputCandidate, InputDevice, MAC_FEED_UID, MAC_INPUT_UID, StartPermit, VirtualOutput,
    };
    use std::{
        process::{Child, Command},
        sync::Arc,
    };

    fn input(device: &crate::OutputDevice) -> InputDevice {
        InputDevice {
            id: device.id.clone(),
            name: device.name.clone(),
        }
    }
    pub fn inputs() -> Result<Vec<InputDevice>, String> {
        start_monitor();
        Ok(devices().inputs.iter().map(input).collect())
    }
    pub fn default_input() -> Result<Option<InputDevice>, String> {
        start_monitor();
        Ok(devices().inputs.iter().find(|d| d.is_default).map(input))
    }
    pub fn input_candidates() -> Result<Vec<InputCandidate>, String> {
        Ok(inputs()?
            .into_iter()
            .map(|input| InputCandidate {
                forwarding_loopback: input.is_forwarding_loopback(),
                physical: false,
                built_in: false,
                input,
            })
            .collect())
    }
    pub fn switch_default_input(_: &str, _: &str) -> Result<(), String> {
        Err("choose a physical PipeWire microphone explicitly".into())
    }
    /// Source and feed observed together in the most recent PipeWire graph.
    pub fn transient_endpoints() -> (bool, bool) {
        start_monitor();
        let graph = devices();
        let input_id = format!("pipewire:{MAC_INPUT_UID}");
        let feed_id = format!("pipewire:{MAC_FEED_UID}");
        (
            graph.inputs.iter().any(|d| d.id == input_id),
            graph.outputs.iter().any(|d| d.id == feed_id),
        )
    }
    pub fn virtual_output() -> Result<VirtualOutput, String> {
        let render_id = format!("pipewire:{MAC_FEED_UID}");
        if transient_endpoints() == (true, true) {
            Ok(VirtualOutput::Ready {
                render_id,
                recording_name: "Oink Microphone".into(),
            })
        } else {
            Ok(VirtualOutput::Missing)
        }
    }
    pub struct Capture(super::Capture);
    impl Capture {
        pub fn start(id: &str, permit: StartPermit, encoder: source::Encoder) -> Result<Self, String> {
            permit.check()?;
            let device = devices()
                .inputs
                .iter()
                .find(|d| d.id == id)
                .cloned()
                .ok_or("PipeWire microphone unavailable")?;
            if input(&device).is_forwarding_loopback() {
                return Err("refusing to capture forwarded microphone".into());
            }
            super::Capture::start(device, Mode::Microphone, encoder).map(Self)
        }
        pub fn error(&self) -> Option<String> {
            self.0.error()
        }
        pub fn stop_after_device_invalidation(&mut self) {
            let _ = self.0.finish();
        }
    }
    pub struct DemandMonitor {
        _subscription: Arc<dyn Fn() + Send + Sync>,
    }
    impl DemandMonitor {
        pub fn with_wake(wake: Arc<dyn Fn() + Send + Sync>) -> Result<Self, String> {
            Ok(Self {
                _subscription: crate::device_notifications::subscribe(wake),
            })
        }
        pub fn revision(&self) -> u64 {
            devices().epoch
        }
        pub fn sample(&self) -> Demand {
            let graph = devices();
            Demand {
                active: !graph.consumers.is_empty(),
                epoch: graph.epoch,
                error: None,
            }
        }
    }
    pub struct Loopback(Child);
    impl Loopback {
        pub fn start() -> Result<Self, String> {
            let sink = format!(
                "node.name={MAC_FEED_UID} node.description=\"Oink Microphone Feed\" media.class=Audio/Sink node.virtual=true priority.session=1"
            );
            let source = format!(
                "node.name={MAC_INPUT_UID} node.description=\"Oink Microphone\" media.class=Audio/Source node.virtual=true priority.session=1"
            );
            Command::new("pw-loopback")
                .args([
                    "--channel-map",
                    "[ FL FR ]",
                    "--capture-props",
                    &sink,
                    "--playback-props",
                    &source,
                ])
                .spawn()
                .map(Self)
                .map_err(|e| format!("pw-loopback: {e}"))
        }
        pub fn running(&mut self) -> bool {
            matches!(self.0.try_wait(), Ok(None))
        }
    }
    impl Drop for Loopback {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }
}
