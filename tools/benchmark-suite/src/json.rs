use std::collections::BTreeMap;

use anyhow::{Result, bail};

use crate::protocol::{
    AdapterInfo, BenchStatus, BenchmarkResult, EnvInfo, FrameMetrics, FrameSample, MicroMetrics,
    RunReport,
};

#[derive(Debug, Clone, PartialEq)]
pub enum JsonValue {
    Null,
    Bool(bool),
    Number(f64),
    String(String),
    Array(Vec<JsonValue>),
    Object(BTreeMap<String, JsonValue>),
}

impl JsonValue {
    pub fn obj(pairs: impl IntoIterator<Item = (&'static str, JsonValue)>) -> Self {
        let mut map = BTreeMap::new();
        for (k, v) in pairs {
            map.insert(k.to_owned(), v);
        }
        JsonValue::Object(map)
    }

    pub fn opt_num(v: Option<f64>) -> Self {
        match v {
            Some(n) if n.is_finite() => JsonValue::Number(n),
            _ => JsonValue::Null,
        }
    }

    pub fn opt_u64(v: Option<u64>) -> Self {
        match v {
            Some(n) => JsonValue::Number(n as f64),
            None => JsonValue::Null,
        }
    }

    pub fn opt_str(v: Option<&str>) -> Self {
        match v {
            Some(s) => JsonValue::String(s.to_owned()),
            None => JsonValue::Null,
        }
    }

    pub fn to_pretty_string(&self) -> String {
        let mut out = String::new();
        write_pretty(self, 0, &mut out);
        out.push('\n');
        out
    }

    pub fn as_obj(&self) -> Option<&BTreeMap<String, JsonValue>> {
        match self {
            JsonValue::Object(m) => Some(m),
            _ => None,
        }
    }

    pub fn as_arr(&self) -> Option<&[JsonValue]> {
        match self {
            JsonValue::Array(a) => Some(a),
            _ => None,
        }
    }

    pub fn as_str(&self) -> Option<&str> {
        match self {
            JsonValue::String(s) => Some(s),
            _ => None,
        }
    }

    pub fn as_bool(&self) -> Option<bool> {
        match self {
            JsonValue::Bool(b) => Some(*b),
            _ => None,
        }
    }

    pub fn as_f64(&self) -> Option<f64> {
        match self {
            JsonValue::Number(n) => Some(*n),
            _ => None,
        }
    }

    pub fn as_u64(&self) -> Option<u64> {
        self.as_f64()
            .filter(|n| n.is_finite() && *n >= 0.0)
            .map(|n| n.round() as u64)
    }
}

fn write_escaped(s: &str, out: &mut String) {
    out.push('"');
    for ch in s.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => {
                out.push_str(&format!("\\u{:04x}", c as u32));
            }
            c => out.push(c),
        }
    }
    out.push('"');
}

fn write_pretty(v: &JsonValue, indent: usize, out: &mut String) {
    match v {
        JsonValue::Null => out.push_str("null"),
        JsonValue::Bool(b) => out.push_str(if *b { "true" } else { "false" }),
        JsonValue::Number(n) => {
            if n.is_finite() {
                if n.fract() == 0.0 && n.abs() < 9.0e15 {
                    out.push_str(&format!("{n:.0}"));
                } else {
                    out.push_str(&format!("{n}"));
                }
            } else {
                out.push_str("null");
            }
        }
        JsonValue::String(s) => write_escaped(s, out),
        JsonValue::Array(items) => {
            if items.is_empty() {
                out.push_str("[]");
                return;
            }
            out.push_str("[\n");
            for (idx, item) in items.iter().enumerate() {
                out.push_str(&"  ".repeat(indent + 1));
                write_pretty(item, indent + 1, out);
                if idx + 1 != items.len() {
                    out.push(',');
                }
                out.push('\n');
            }
            out.push_str(&"  ".repeat(indent));
            out.push(']');
        }
        JsonValue::Object(map) => {
            if map.is_empty() {
                out.push_str("{}");
                return;
            }
            out.push_str("{\n");
            let len = map.len();
            for (idx, (k, val)) in map.iter().enumerate() {
                out.push_str(&"  ".repeat(indent + 1));
                write_escaped(k, out);
                out.push_str(": ");
                write_pretty(val, indent + 1, out);
                if idx + 1 != len {
                    out.push(',');
                }
                out.push('\n');
            }
            out.push_str(&"  ".repeat(indent));
            out.push('}');
        }
    }
}

pub fn parse(input: &str) -> Result<JsonValue> {
    let mut p = Parser {
        bytes: input.as_bytes(),
        pos: 0,
    };
    p.skip_ws();
    let val = p.parse_value()?;
    p.skip_ws();
    if p.pos != p.bytes.len() {
        bail!("trailing characters in JSON at byte {}", p.pos);
    }
    Ok(val)
}

struct Parser<'a> {
    bytes: &'a [u8],
    pos: usize,
}

impl<'a> Parser<'a> {
    fn peek(&self) -> Option<u8> {
        self.bytes.get(self.pos).copied()
    }

    fn next(&mut self) -> Option<u8> {
        let b = self.peek()?;
        self.pos += 1;
        Some(b)
    }

    fn skip_ws(&mut self) {
        while matches!(self.peek(), Some(b' ' | b'\n' | b'\r' | b'\t')) {
            self.pos += 1;
        }
    }

    fn parse_value(&mut self) -> Result<JsonValue> {
        self.skip_ws();
        match self.peek() {
            Some(b'n') => self.parse_lit(b"null", JsonValue::Null),
            Some(b't') => self.parse_lit(b"true", JsonValue::Bool(true)),
            Some(b'f') => self.parse_lit(b"false", JsonValue::Bool(false)),
            Some(b'"') => Ok(JsonValue::String(self.parse_string()?)),
            Some(b'[') => self.parse_array(),
            Some(b'{') => self.parse_object(),
            Some(b'-' | b'0'..=b'9') => self.parse_number(),
            Some(b) => bail!("unexpected byte '{}' at {}", b as char, self.pos),
            None => bail!("unexpected EOF in JSON"),
        }
    }

    fn parse_lit(&mut self, lit: &[u8], val: JsonValue) -> Result<JsonValue> {
        if self.bytes.get(self.pos..self.pos + lit.len()) == Some(lit) {
            self.pos += lit.len();
            Ok(val)
        } else {
            bail!("invalid JSON literal at {}", self.pos);
        }
    }

    fn parse_string(&mut self) -> Result<String> {
        if self.next() != Some(b'"') {
            bail!("expected '\"' at {}", self.pos);
        }
        let mut out = String::new();
        while let Some(b) = self.next() {
            match b {
                b'"' => return Ok(out),
                b'\\' => match self.next() {
                    Some(b'"') => out.push('"'),
                    Some(b'\\') => out.push('\\'),
                    Some(b'/') => out.push('/'),
                    Some(b'b') => out.push('\x08'),
                    Some(b'f') => out.push('\x0c'),
                    Some(b'n') => out.push('\n'),
                    Some(b'r') => out.push('\r'),
                    Some(b't') => out.push('\t'),
                    Some(b'u') => {
                        let hex = self
                            .bytes
                            .get(self.pos..self.pos + 4)
                            .ok_or_else(|| anyhow::anyhow!("truncated \\u escape"))?;
                        let code = u32::from_str_radix(std::str::from_utf8(hex)?, 16)?;
                        self.pos += 4;
                        let ch = char::from_u32(code).unwrap_or('\u{FFFD}');
                        out.push(ch);
                    }
                    _ => bail!("invalid escape at {}", self.pos),
                },
                c => {
                    // Decode UTF-8 multi-byte sequence if needed.
                    if c < 0x80 {
                        out.push(c as char);
                    } else {
                        let start = self.pos - 1;
                        let width = if c & 0xe0 == 0xc0 {
                            2
                        } else if c & 0xf0 == 0xe0 {
                            3
                        } else if c & 0xf8 == 0xf0 {
                            4
                        } else {
                            bail!("invalid UTF-8 lead byte at {start}");
                        };
                        let end = start + width;
                        let slice = self
                            .bytes
                            .get(start..end)
                            .ok_or_else(|| anyhow::anyhow!("truncated UTF-8"))?;
                        out.push_str(std::str::from_utf8(slice)?);
                        self.pos = end;
                    }
                }
            }
        }
        bail!("unterminated JSON string");
    }

    fn parse_number(&mut self) -> Result<JsonValue> {
        let start = self.pos;
        if self.peek() == Some(b'-') {
            self.pos += 1;
        }
        while matches!(
            self.peek(),
            Some(b'0'..=b'9' | b'.' | b'e' | b'E' | b'+' | b'-')
        ) {
            self.pos += 1;
        }
        let s = std::str::from_utf8(&self.bytes[start..self.pos])?;
        let n: f64 = s.parse()?;
        Ok(JsonValue::Number(n))
    }

    fn parse_array(&mut self) -> Result<JsonValue> {
        self.pos += 1; // '['
        let mut items = Vec::new();
        self.skip_ws();
        if self.peek() == Some(b']') {
            self.pos += 1;
            return Ok(JsonValue::Array(items));
        }
        loop {
            items.push(self.parse_value()?);
            self.skip_ws();
            match self.next() {
                Some(b',') => continue,
                Some(b']') => return Ok(JsonValue::Array(items)),
                _ => bail!("expected ',' or ']' at {}", self.pos),
            }
        }
    }

    fn parse_object(&mut self) -> Result<JsonValue> {
        self.pos += 1; // '{'
        let mut map = BTreeMap::new();
        self.skip_ws();
        if self.peek() == Some(b'}') {
            self.pos += 1;
            return Ok(JsonValue::Object(map));
        }
        loop {
            self.skip_ws();
            let key = self.parse_string()?;
            self.skip_ws();
            if self.next() != Some(b':') {
                bail!("expected ':' at {}", self.pos);
            }
            let val = self.parse_value()?;
            map.insert(key, val);
            self.skip_ws();
            match self.next() {
                Some(b',') => continue,
                Some(b'}') => return Ok(JsonValue::Object(map)),
                _ => bail!("expected ',' or '}}' at {}", self.pos),
            }
        }
    }
}

impl RunReport {
    pub fn to_json(&self) -> JsonValue {
        let adapter = JsonValue::obj([
            ("name", JsonValue::String(self.adapter.name.clone())),
            ("fork", JsonValue::String(self.adapter.fork.clone())),
            (
                "protocol_version",
                JsonValue::Number(f64::from(self.adapter.protocol_version)),
            ),
            (
                "capabilities",
                JsonValue::Array(
                    self.adapter
                        .capabilities
                        .iter()
                        .cloned()
                        .map(JsonValue::String)
                        .collect(),
                ),
            ),
        ]);
        let env = JsonValue::obj([
            ("os", JsonValue::String(self.environment.os.clone())),
            ("arch", JsonValue::String(self.environment.arch.clone())),
            (
                "cpu_model",
                JsonValue::String(self.environment.cpu_model.clone()),
            ),
            (
                "cpu_cores",
                JsonValue::Number(self.environment.cpu_cores as f64),
            ),
            (
                "total_ram_bytes",
                JsonValue::opt_u64(self.environment.total_ram_bytes),
            ),
            (
                "gpu_available",
                JsonValue::Bool(self.environment.gpu_available),
            ),
            (
                "gpu_backend",
                JsonValue::String(self.environment.gpu_backend.clone()),
            ),
            (
                "gpu_device",
                JsonValue::String(self.environment.gpu_device.clone()),
            ),
            (
                "gpu_vendor",
                JsonValue::String(self.environment.gpu_vendor.clone()),
            ),
            (
                "driver_info",
                JsonValue::String(self.environment.driver_info.clone()),
            ),
            (
                "rustc_version",
                JsonValue::String(self.environment.rustc_version.clone()),
            ),
            (
                "build_profile",
                JsonValue::String(self.environment.build_profile.clone()),
            ),
            (
                "feature_flags",
                JsonValue::Array(
                    self.environment
                        .feature_flags
                        .iter()
                        .cloned()
                        .map(JsonValue::String)
                        .collect(),
                ),
            ),
            (
                "git_commit",
                JsonValue::String(self.environment.git_commit.clone()),
            ),
            (
                "git_branch",
                JsonValue::String(self.environment.git_branch.clone()),
            ),
            ("git_dirty", JsonValue::Bool(self.environment.git_dirty)),
            (
                "cpu_only_flag",
                JsonValue::Bool(self.environment.cpu_only_flag),
            ),
        ]);
        let benches = self.benchmarks.iter().map(bench_to_json).collect();
        JsonValue::obj([
            (
                "protocol_version",
                JsonValue::Number(f64::from(self.protocol_version)),
            ),
            ("harness_hash", JsonValue::String(self.harness_hash.clone())),
            (
                "fingerprints",
                self.fingerprints.as_ref().map_or(
                    JsonValue::Null,
                    crate::protocol::BenchmarkFingerprints::to_json,
                ),
            ),
            ("adapter", adapter),
            ("environment", env),
            ("profile", JsonValue::String(self.profile.clone())),
            ("seed", JsonValue::String(self.seed.to_string())),
            (
                "timestamp_utc",
                JsonValue::String(self.timestamp_utc.clone()),
            ),
            ("benchmarks", JsonValue::Array(benches)),
        ])
    }

    pub fn from_json_str(raw: &str) -> Result<Self> {
        let root = parse(raw)?;
        let obj = root
            .as_obj()
            .ok_or_else(|| anyhow::anyhow!("report root must be an object"))?;
        let get = |k: &str| {
            obj.get(k)
                .ok_or_else(|| anyhow::anyhow!("missing field `{k}`"))
        };
        let protocol_version = get("protocol_version")?.as_u64().unwrap_or(0) as u32;
        let a = get("adapter")?
            .as_obj()
            .ok_or_else(|| anyhow::anyhow!("invalid adapter"))?;
        let adapter = AdapterInfo {
            name: a
                .get("name")
                .and_then(JsonValue::as_str)
                .unwrap_or("unknown")
                .to_owned(),
            fork: a
                .get("fork")
                .and_then(JsonValue::as_str)
                .unwrap_or("unknown")
                .to_owned(),
            protocol_version: a
                .get("protocol_version")
                .and_then(JsonValue::as_u64)
                .unwrap_or(0) as u32,
            capabilities: a
                .get("capabilities")
                .and_then(JsonValue::as_arr)
                .map(|arr| {
                    arr.iter()
                        .filter_map(JsonValue::as_str)
                        .map(str::to_owned)
                        .collect()
                })
                .unwrap_or_default(),
        };
        let e = get("environment")?
            .as_obj()
            .ok_or_else(|| anyhow::anyhow!("invalid environment"))?;
        let es = |k: &str| {
            e.get(k)
                .and_then(JsonValue::as_str)
                .unwrap_or("")
                .to_owned()
        };
        let environment = EnvInfo {
            os: es("os"),
            arch: es("arch"),
            cpu_model: es("cpu_model"),
            cpu_cores: e.get("cpu_cores").and_then(JsonValue::as_u64).unwrap_or(1) as usize,
            total_ram_bytes: e.get("total_ram_bytes").and_then(JsonValue::as_u64),
            gpu_available: e
                .get("gpu_available")
                .and_then(JsonValue::as_bool)
                .unwrap_or(false),
            gpu_backend: es("gpu_backend"),
            gpu_device: es("gpu_device"),
            gpu_vendor: es("gpu_vendor"),
            driver_info: es("driver_info"),
            rustc_version: es("rustc_version"),
            build_profile: es("build_profile"),
            feature_flags: e
                .get("feature_flags")
                .and_then(JsonValue::as_arr)
                .map(|arr| {
                    arr.iter()
                        .filter_map(JsonValue::as_str)
                        .map(str::to_owned)
                        .collect()
                })
                .unwrap_or_default(),
            git_commit: es("git_commit"),
            git_branch: es("git_branch"),
            git_dirty: e
                .get("git_dirty")
                .and_then(JsonValue::as_bool)
                .unwrap_or(false),
            cpu_only_flag: e
                .get("cpu_only_flag")
                .and_then(JsonValue::as_bool)
                .unwrap_or(false),
        };
        let benchmarks = get("benchmarks")?
            .as_arr()
            .ok_or_else(|| anyhow::anyhow!("benchmarks must be an array"))?
            .iter()
            .map(bench_from_json)
            .collect::<Result<Vec<_>>>()?;
        Ok(Self {
            harness_hash: obj
                .get("harness_hash")
                .and_then(JsonValue::as_str)
                .unwrap_or_default()
                .to_owned(),
            fingerprints: obj
                .get("fingerprints")
                .filter(|value| !matches!(value, JsonValue::Null))
                .map(crate::protocol::BenchmarkFingerprints::from_json)
                .transpose()?,
            protocol_version,
            adapter,
            environment,
            profile: get("profile")?.as_str().unwrap_or("standard").to_owned(),
            seed: get("seed")?
                .as_str()
                .and_then(|value| value.parse().ok())
                .or_else(|| get("seed").ok()?.as_u64())
                .ok_or_else(|| anyhow::anyhow!("invalid seed"))?,
            timestamp_utc: get("timestamp_utc")?.as_str().unwrap_or("").to_owned(),
            benchmarks,
        })
    }
}

impl crate::protocol::BenchmarkFingerprints {
    pub fn to_json(&self) -> JsonValue {
        JsonValue::obj([
            ("protocol", JsonValue::String(self.protocol.clone())),
            ("workloads", JsonValue::String(self.workloads.clone())),
            ("methodology", JsonValue::String(self.methodology.clone())),
            ("adapter", JsonValue::String(self.adapter.clone())),
            (
                "production_revision",
                JsonValue::String(self.production_revision.clone()),
            ),
            ("toolchain", JsonValue::String(self.toolchain.clone())),
            ("target", JsonValue::String(self.target.clone())),
            ("dependencies", JsonValue::String(self.dependencies.clone())),
        ])
    }

    fn from_json(value: &JsonValue) -> Result<Self> {
        let fields = value
            .as_obj()
            .ok_or_else(|| anyhow::anyhow!("invalid fingerprint object"))?;
        let field = |key| {
            fields
                .get(key)
                .and_then(JsonValue::as_str)
                .filter(|value| !value.is_empty())
                .map(str::to_owned)
                .ok_or_else(|| anyhow::anyhow!("missing fingerprint `{key}`"))
        };
        Ok(Self {
            protocol: field("protocol")?,
            workloads: field("workloads")?,
            methodology: field("methodology")?,
            adapter: field("adapter")?,
            production_revision: field("production_revision")?,
            toolchain: field("toolchain")?,
            target: field("target")?,
            dependencies: field("dependencies")?,
        })
    }
}

fn bench_to_json(b: &BenchmarkResult) -> JsonValue {
    let fm = match &b.frame_metrics {
        None => JsonValue::Null,
        Some(f) => JsonValue::obj([
            ("frames", JsonValue::Number(f.frames as f64)),
            ("synthetic_avg_fps", JsonValue::Number(f.synthetic_avg_fps)),
            ("low_1pct_fps", JsonValue::Number(f.low_1pct_fps)),
            ("low_1pct_avg_fps", JsonValue::Number(f.low_1pct_avg_fps)),
            ("low_0_1pct_fps", JsonValue::Number(f.low_0_1pct_fps)),
            ("avg_frame_ms", JsonValue::Number(f.avg_frame_ms)),
            ("median_frame_ms", JsonValue::Number(f.median_frame_ms)),
            ("p95_frame_ms", JsonValue::Number(f.p95_frame_ms)),
            ("p99_frame_ms", JsonValue::Number(f.p99_frame_ms)),
            ("p99_9_frame_ms", JsonValue::Number(f.p99_9_frame_ms)),
            ("worst_frame_ms", JsonValue::Number(f.worst_frame_ms)),
            ("cpu_avg_ms", JsonValue::Number(f.cpu_avg_ms)),
            ("gpu_avg_ms", JsonValue::opt_num(f.gpu_avg_ms)),
            ("sync_avg_ms", JsonValue::Number(f.sync_avg_ms)),
            ("ram_peak_bytes", JsonValue::opt_u64(f.ram_peak_bytes)),
            ("vram_peak_bytes", JsonValue::opt_u64(f.vram_peak_bytes)),
            ("cv_pct", JsonValue::Number(f.cv_pct)),
            ("unstable", JsonValue::Bool(f.unstable)),
            ("fps_note", JsonValue::String(f.fps_note.clone())),
        ]),
    };
    let mm = match &b.micro_metrics {
        None => JsonValue::Null,
        Some(m) => JsonValue::obj([
            ("ops_per_sec", JsonValue::Number(m.ops_per_sec)),
            ("latency_avg_us", JsonValue::Number(m.latency_avg_us)),
            ("latency_median_us", JsonValue::Number(m.latency_median_us)),
            ("latency_p95_us", JsonValue::Number(m.latency_p95_us)),
            ("latency_p99_us", JsonValue::Number(m.latency_p99_us)),
            ("latency_worst_us", JsonValue::Number(m.latency_worst_us)),
            ("throughput_mb_s", JsonValue::opt_num(m.throughput_mb_s)),
            ("cpu_time_ms", JsonValue::Number(m.cpu_time_ms)),
            ("gpu_time_ms", JsonValue::opt_num(m.gpu_time_ms)),
            ("sync_time_ms", JsonValue::opt_num(m.sync_time_ms)),
            ("compile_time_ms", JsonValue::opt_num(m.compile_time_ms)),
            ("bvh_build_ms", JsonValue::opt_num(m.bvh_build_ms)),
            ("bvh_traverse_ms", JsonValue::opt_num(m.bvh_traverse_ms)),
            ("queue_depth", JsonValue::opt_u64(m.queue_depth)),
            ("ram_peak_bytes", JsonValue::opt_u64(m.ram_peak_bytes)),
            ("vram_peak_bytes", JsonValue::opt_u64(m.vram_peak_bytes)),
            ("cv_pct", JsonValue::Number(m.cv_pct)),
            ("unstable", JsonValue::Bool(m.unstable)),
        ]),
    };
    let fs = b
        .frame_samples
        .iter()
        .map(|s| {
            JsonValue::obj([
                ("round", JsonValue::Number(s.round as f64)),
                ("frame_index", JsonValue::Number(s.frame_index as f64)),
                ("frame_ms", JsonValue::Number(s.frame_ms)),
                ("cpu_ms", JsonValue::Number(s.cpu_ms)),
                ("gpu_ms", JsonValue::opt_num(s.gpu_ms)),
                ("sync_ms", JsonValue::Number(s.sync_ms)),
                ("rss_bytes", JsonValue::opt_u64(s.rss_bytes)),
                ("vram_bytes", JsonValue::opt_u64(s.vram_bytes)),
            ])
        })
        .collect();
    let mut extra_obj = BTreeMap::new();
    for (k, v) in &b.extra {
        extra_obj.insert(k.clone(), JsonValue::String(v.clone()));
    }
    JsonValue::obj([
        ("suite", JsonValue::String(b.suite.clone())),
        ("name", JsonValue::String(b.name.clone())),
        (
            "workload_version",
            JsonValue::Number(f64::from(b.workload_version)),
        ),
        ("seed", JsonValue::String(b.seed.to_string())),
        ("is_gpu", JsonValue::Bool(b.is_gpu)),
        ("status", JsonValue::String(b.status.as_str().to_owned())),
        ("reason", JsonValue::opt_str(b.reason.as_deref())),
        ("correctness_ok", JsonValue::Bool(b.correctness_ok)),
        (
            "correctness_digest",
            JsonValue::String(b.correctness_digest.clone()),
        ),
        ("init_ms", JsonValue::Number(b.init_ms)),
        ("compile_ms", JsonValue::Number(b.compile_ms)),
        ("warmup_iters", JsonValue::Number(b.warmup_iters as f64)),
        ("measured_iters", JsonValue::Number(b.measured_iters as f64)),
        (
            "samples_ms",
            JsonValue::Array(
                b.samples_ms
                    .iter()
                    .copied()
                    .map(JsonValue::Number)
                    .collect(),
            ),
        ),
        (
            "run_medians_ms",
            JsonValue::Array(
                b.run_medians_ms
                    .iter()
                    .copied()
                    .map(JsonValue::Number)
                    .collect(),
            ),
        ),
        ("frame_metrics", fm),
        ("micro_metrics", mm),
        ("frame_samples", JsonValue::Array(fs)),
        ("extra", JsonValue::Object(extra_obj)),
    ])
}

fn bench_from_json(v: &JsonValue) -> Result<BenchmarkResult> {
    let o = v
        .as_obj()
        .ok_or_else(|| anyhow::anyhow!("benchmark entry must be an object"))?;
    let s = |k: &str| {
        o.get(k)
            .and_then(JsonValue::as_str)
            .unwrap_or("")
            .to_owned()
    };
    let f = |k: &str| o.get(k).and_then(JsonValue::as_f64).unwrap_or(0.0);
    let u = |k: &str| o.get(k).and_then(JsonValue::as_u64).unwrap_or(0);
    let status = BenchStatus::parse(&s("status")).unwrap_or(BenchStatus::Error);
    let frame_metrics = o
        .get("frame_metrics")
        .and_then(JsonValue::as_obj)
        .map(|m| FrameMetrics {
            frames: m.get("frames").and_then(JsonValue::as_u64).unwrap_or(0) as usize,
            synthetic_avg_fps: m
                .get("synthetic_avg_fps")
                .and_then(JsonValue::as_f64)
                .unwrap_or(0.0),
            low_1pct_fps: m
                .get("low_1pct_fps")
                .and_then(JsonValue::as_f64)
                .unwrap_or(0.0),
            low_1pct_avg_fps: m
                .get("low_1pct_avg_fps")
                .and_then(JsonValue::as_f64)
                .unwrap_or_else(|| {
                    m.get("low_1pct_fps")
                        .and_then(JsonValue::as_f64)
                        .unwrap_or(0.0)
                }),
            low_0_1pct_fps: m
                .get("low_0_1pct_fps")
                .and_then(JsonValue::as_f64)
                .unwrap_or(0.0),
            avg_frame_ms: m
                .get("avg_frame_ms")
                .and_then(JsonValue::as_f64)
                .unwrap_or(0.0),
            median_frame_ms: m
                .get("median_frame_ms")
                .and_then(JsonValue::as_f64)
                .unwrap_or(0.0),
            p95_frame_ms: m
                .get("p95_frame_ms")
                .and_then(JsonValue::as_f64)
                .unwrap_or(0.0),
            p99_frame_ms: m
                .get("p99_frame_ms")
                .and_then(JsonValue::as_f64)
                .unwrap_or(0.0),
            p99_9_frame_ms: m
                .get("p99_9_frame_ms")
                .and_then(JsonValue::as_f64)
                .unwrap_or(0.0),
            worst_frame_ms: m
                .get("worst_frame_ms")
                .and_then(JsonValue::as_f64)
                .unwrap_or(0.0),
            cpu_avg_ms: m
                .get("cpu_avg_ms")
                .and_then(JsonValue::as_f64)
                .unwrap_or(0.0),
            gpu_avg_ms: m.get("gpu_avg_ms").and_then(JsonValue::as_f64),
            sync_avg_ms: m
                .get("sync_avg_ms")
                .and_then(JsonValue::as_f64)
                .unwrap_or(0.0),
            ram_peak_bytes: m.get("ram_peak_bytes").and_then(JsonValue::as_u64),
            vram_peak_bytes: m.get("vram_peak_bytes").and_then(JsonValue::as_u64),
            cv_pct: m.get("cv_pct").and_then(JsonValue::as_f64).unwrap_or(0.0),
            unstable: m
                .get("unstable")
                .and_then(JsonValue::as_bool)
                .unwrap_or(false),
            fps_note: m
                .get("fps_note")
                .and_then(JsonValue::as_str)
                .unwrap_or("")
                .to_owned(),
        });
    let micro_metrics = o
        .get("micro_metrics")
        .and_then(JsonValue::as_obj)
        .map(|m| MicroMetrics {
            ops_per_sec: m
                .get("ops_per_sec")
                .and_then(JsonValue::as_f64)
                .unwrap_or(0.0),
            latency_avg_us: m
                .get("latency_avg_us")
                .and_then(JsonValue::as_f64)
                .unwrap_or(0.0),
            latency_median_us: m
                .get("latency_median_us")
                .and_then(JsonValue::as_f64)
                .unwrap_or(0.0),
            latency_p95_us: m
                .get("latency_p95_us")
                .and_then(JsonValue::as_f64)
                .unwrap_or(0.0),
            latency_p99_us: m
                .get("latency_p99_us")
                .and_then(JsonValue::as_f64)
                .unwrap_or(0.0),
            latency_worst_us: m
                .get("latency_worst_us")
                .and_then(JsonValue::as_f64)
                .unwrap_or(0.0),
            throughput_mb_s: m.get("throughput_mb_s").and_then(JsonValue::as_f64),
            cpu_time_ms: m
                .get("cpu_time_ms")
                .and_then(JsonValue::as_f64)
                .unwrap_or(0.0),
            gpu_time_ms: m.get("gpu_time_ms").and_then(JsonValue::as_f64),
            sync_time_ms: m.get("sync_time_ms").and_then(JsonValue::as_f64),
            compile_time_ms: m.get("compile_time_ms").and_then(JsonValue::as_f64),
            bvh_build_ms: m.get("bvh_build_ms").and_then(JsonValue::as_f64),
            bvh_traverse_ms: m.get("bvh_traverse_ms").and_then(JsonValue::as_f64),
            queue_depth: m.get("queue_depth").and_then(JsonValue::as_u64),
            ram_peak_bytes: m.get("ram_peak_bytes").and_then(JsonValue::as_u64),
            vram_peak_bytes: m.get("vram_peak_bytes").and_then(JsonValue::as_u64),
            cv_pct: m.get("cv_pct").and_then(JsonValue::as_f64).unwrap_or(0.0),
            unstable: m
                .get("unstable")
                .and_then(JsonValue::as_bool)
                .unwrap_or(false),
        });
    let frame_samples = o
        .get("frame_samples")
        .and_then(JsonValue::as_arr)
        .map(|arr| {
            arr.iter()
                .filter_map(|item| {
                    let m = item.as_obj()?;
                    Some(FrameSample {
                        round: m.get("round").and_then(JsonValue::as_u64).unwrap_or(0) as usize,
                        frame_index: m
                            .get("frame_index")
                            .and_then(JsonValue::as_u64)
                            .unwrap_or(0) as usize,
                        frame_ms: m.get("frame_ms").and_then(JsonValue::as_f64).unwrap_or(0.0),
                        cpu_ms: m.get("cpu_ms").and_then(JsonValue::as_f64).unwrap_or(0.0),
                        gpu_ms: m.get("gpu_ms").and_then(JsonValue::as_f64),
                        sync_ms: m.get("sync_ms").and_then(JsonValue::as_f64).unwrap_or(0.0),
                        rss_bytes: m.get("rss_bytes").and_then(JsonValue::as_u64),
                        vram_bytes: m.get("vram_bytes").and_then(JsonValue::as_u64),
                    })
                })
                .collect()
        })
        .unwrap_or_default();
    let mut extra = BTreeMap::new();
    if let Some(ex) = o.get("extra").and_then(JsonValue::as_obj) {
        for (k, val) in ex {
            if let Some(vs) = val.as_str() {
                extra.insert(k.clone(), vs.to_owned());
            }
        }
    }
    Ok(BenchmarkResult {
        suite: s("suite"),
        name: s("name"),
        workload_version: u("workload_version") as u32,
        seed: o
            .get("seed")
            .and_then(JsonValue::as_str)
            .and_then(|v| v.parse().ok())
            .unwrap_or_else(|| u("seed")),
        is_gpu: o
            .get("is_gpu")
            .and_then(JsonValue::as_bool)
            .unwrap_or(false),
        status,
        reason: o
            .get("reason")
            .and_then(JsonValue::as_str)
            .map(str::to_owned),
        correctness_ok: o
            .get("correctness_ok")
            .and_then(JsonValue::as_bool)
            .unwrap_or(false),
        correctness_digest: s("correctness_digest"),
        init_ms: f("init_ms"),
        compile_ms: f("compile_ms"),
        warmup_iters: u("warmup_iters") as usize,
        measured_iters: u("measured_iters") as usize,
        samples_ms: o
            .get("samples_ms")
            .and_then(JsonValue::as_arr)
            .map(|a| a.iter().filter_map(JsonValue::as_f64).collect())
            .unwrap_or_default(),
        run_medians_ms: o
            .get("run_medians_ms")
            .and_then(JsonValue::as_arr)
            .map(|a| a.iter().filter_map(JsonValue::as_f64).collect())
            .unwrap_or_default(),
        frame_metrics,
        micro_metrics,
        frame_samples,
        extra,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn json_round_trip_handles_escapes_and_numbers() {
        let val = JsonValue::obj([
            ("text", JsonValue::String("line1\n\"quoted\"\\ok".into())),
            ("num", JsonValue::Number(12.5)),
            ("nan", JsonValue::opt_num(Some(f64::NAN))),
            ("arr", JsonValue::Array(vec![JsonValue::Bool(true)])),
        ]);
        let encoded = val.to_pretty_string();
        let decoded = parse(&encoded).unwrap();
        assert_eq!(val, decoded);
    }
}
