//! Test of the person finder on published recordings with several people.
//!
//! Three datasets are understood: the UWB RTI Experimental Dataset (Park and Jang, 2026), the
//! multiple target tracking dataset of the University of Utah (Bocca et al., 2014), and the
//! sub-GHz dataset of the University of Antwerp (2020). docs/field-evidence.md, section 7, has
//! the sources and the scoring rules.

use std::fmt::Write as _;

use crate::error::CoreError;
use crate::json::Json;
use crate::layout::Normal;
use crate::mat_file::{MatValue, read_mat};
use crate::people::{Person, PersonFinder};
use crate::rti::{RtiNode, RtiRoomGeometry, RtiSolver};

/// Spacing of candidate positions, in meters.
const STEP_M: f64 = 0.1;
/// Links shorter than this are left out, in meters.
const MIN_LINK_M: f64 = 0.25;
/// Resamples for confidence intervals.
const RESAMPLES: usize = 2_000;
/// Parts that a recording of moving people is split into for confidence intervals.
const PARTS: usize = 20;
/// Pre-registered minimum point coverage per person count (`docs/field-evidence.md`, section 7).
pub const RING_GOAL_POINT_COVERAGE: f64 = 0.85;
/// Pre-registered minimum 95% group-resampled CI upper bound per person count.
pub const RING_GOAL_CI_UPPER_COVERAGE: f64 = 0.90;
/// Pre-registered maximum median ring radius per person count, in meters.
pub const RING_GOAL_MAX_MEDIAN_M: f64 = 1.0;
/// Pre-registered maximum empty-room false-person rate (`<= 1 in 100`).
pub const RING_GOAL_MAX_EMPTY_RATE: f64 = 0.01;

type Point = (f64, f64);

fn bad(what: impl Into<String>) -> CoreError {
    CoreError::Format(what.into())
}

/// Signal strengths over time from one node to another on one channel, in dBm.
#[derive(Debug, Clone, PartialEq)]
pub struct Series {
    /// Sending and receiving node, in any order.
    pub nodes: (usize, usize),
    /// One value per cycle. Values that are not below 0 dBm mean "not received".
    pub dbm: Vec<f32>,
}

fn received(v: f32) -> Option<f32> {
    (v < 0.0).then_some(v)
}

fn mean(values: impl Iterator<Item = f32>) -> Option<f32> {
    let (n, sum) = values.fold((0_u32, 0.0_f64), |(n, s), v| (n + 1, s + f64::from(v)));
    (n > 0).then(|| (sum / f64::from(n)) as f32)
}

fn deviation(values: &[f32]) -> Option<f32> {
    let m = mean(values.iter().copied())?;
    let n = values.len().checked_sub(1).filter(|n| *n > 0)?;
    let sum: f32 = values.iter().map(|v| (v - m).powi(2)).sum();
    Some((sum / n as f32).sqrt())
}

fn median(mut values: Vec<f32>) -> Option<f32> {
    values.sort_by(f32::total_cmp);
    values.get(values.len() / 2).copied()
}

/// Where the nodes are, and which pairs count as links.
#[derive(Debug, Clone, PartialEq)]
pub struct Mesh {
    nodes: Vec<Point>,
    links: Vec<(usize, usize)>,
}

impl Mesh {
    /// A mesh of `nodes` whose links are the pairs that `pairs` names.
    fn new(nodes: Vec<Point>, pairs: impl Iterator<Item = (usize, usize)>) -> Self {
        let mut links: Vec<(usize, usize)> = pairs
            .map(|(a, b)| (a.min(b), a.max(b)))
            .filter(|&(a, b)| match (nodes.get(a), nodes.get(b)) {
                (Some(p), Some(q)) => (p.0 - q.0).hypot(p.1 - q.1) > MIN_LINK_M,
                _ => false,
            })
            .collect();
        links.sort_unstable();
        links.dedup();
        Self { nodes, links }
    }

    fn link(&self, (a, b): (usize, usize)) -> Option<usize> {
        self.links.binary_search(&(a.min(b), a.max(b))).ok()
    }

    /// Corners of the area that the nodes span.
    fn corners(&self) -> (Point, Point) {
        let fold = |f: fn(f64, f64) -> f64, start: f64| {
            self.nodes
                .iter()
                .fold((start, start), |c, n| (f(c.0, n.0), f(c.1, n.1)))
        };
        (
            fold(f64::min, f64::INFINITY),
            fold(f64::max, f64::NEG_INFINITY),
        )
    }

    /// Loss of each link in the cycles `cycles`, averaged over them, both directions and all
    /// channels.
    fn losses(
        &self,
        series: &[Series],
        baseline: &[Option<f32>],
        cycles: std::ops::Range<usize>,
    ) -> Vec<Option<f32>> {
        let mut sums = vec![(0_u32, 0.0_f32); self.links.len()];
        for (s, base) in series.iter().zip(baseline) {
            let (Some(link), Some(base)) = (self.link(s.nodes), base) else {
                continue;
            };
            let values = s.dbm.get(cycles.clone()).unwrap_or_default();
            for v in values.iter().copied().filter_map(received) {
                sums[link].0 += 1;
                sums[link].1 += base - v;
            }
        }
        sums.iter()
            .map(|(n, sum)| (*n > 0).then(|| sum / *n as f32))
            .collect()
    }

    /// Spread of each link around its own mean over single cycles, in dB.
    fn noise(&self, series: &[Series], cycles: std::ops::Range<usize>) -> Vec<Option<f32>> {
        let own = baseline(series, cycles.clone());
        let mut values = vec![Vec::new(); self.links.len()];
        for t in cycles {
            for (list, loss) in values.iter_mut().zip(self.losses(series, &own, t..t + 1)) {
                list.extend(loss);
            }
        }
        values.iter().map(|v| deviation(v)).collect()
    }
}

fn baseline(series: &[Series], cycles: std::ops::Range<usize>) -> Vec<Option<f32>> {
    series
        .iter()
        .map(|s| {
            let values = s.dbm.get(cycles.clone()).unwrap_or_default();
            mean(values.iter().copied().filter_map(received))
        })
        .collect()
}

fn cycles(series: &[Series]) -> usize {
    series.iter().map(|s| s.dbm.len()).min().unwrap_or(0)
}

/// One recording with people in it, and what is known about the room without them.
#[derive(Debug, Clone, PartialEq)]
pub struct Recording {
    /// Name for the report.
    pub name: String,
    mesh: Mesh,
    series: Vec<Series>,
    baseline: Vec<Option<f32>>,
    noise: Vec<Option<f32>>,
    /// Positions of each person, one per cycle or a single one for people who stand still.
    people: Vec<Vec<Point>>,
    /// Recordings with the same group are not independent. `None` splits this one in parts.
    group: Option<usize>,
}

/// A stretch of the empty room.
#[derive(Debug, Clone, PartialEq)]
pub struct EmptyRoom {
    mesh: Mesh,
    series: Vec<Series>,
}

/// Everything read from one dataset.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Dataset {
    /// Recordings with people.
    pub recordings: Vec<Recording>,
    /// Empty rooms. Some datasets have none.
    pub empty: Vec<EmptyRoom>,
}

impl Dataset {
    /// Add one recording that comes with an empty room.
    fn add(
        &mut self,
        name: &str,
        mesh: &Mesh,
        empty: &[Series],
        series: Vec<Series>,
        people: Vec<Vec<Point>>,
        group: Option<usize>,
    ) {
        let all = 0..cycles(empty);
        self.recordings.push(Recording {
            name: name.to_owned(),
            baseline: baseline(empty, all.clone()),
            noise: mesh.noise(empty, all),
            mesh: mesh.clone(),
            series,
            people,
            group,
        });
    }

    fn add_empty(&mut self, mesh: &Mesh, series: Vec<Series>) {
        self.empty.push(EmptyRoom {
            mesh: mesh.clone(),
            series,
        });
    }
}

// ---- University of Utah -------------------------------------------------------------------

fn only<'a>(vars: &'a [(String, MatValue)], name: &str) -> Result<&'a MatValue, CoreError> {
    vars.iter()
        .find(|(n, _)| n == name)
        .map(|(_, v)| v)
        .ok_or_else(|| bad(format!("no variable '{name}'")))
}

/// Channels of cells, one cell per pair of nodes, each with one value per cycle.
fn utah_series(file: &[u8], nodes: usize) -> Result<Vec<Series>, CoreError> {
    let vars = read_mat(file)?;
    let (_, channels) = vars.first().ok_or_else(|| bad("empty MAT file"))?;
    let mut out = Vec::new();
    for channel in channels.cells()? {
        let cells = channel.cells()?;
        if cells.len() != nodes * nodes {
            return Err(bad("the number of links does not fit the nodes"));
        }
        for (i, cell) in cells.iter().enumerate() {
            let pair = (i % nodes, i / nodes);
            if pair.0 != pair.1 {
                out.push(Series {
                    nodes: pair,
                    dbm: cell.numbers()?.iter().map(|v| *v as f32).collect(),
                });
            }
        }
    }
    Ok(out)
}

impl Dataset {
    /// Read one folder of the Utah dataset: the node positions, then the empty-room recording,
    /// the test recording and the true positions.
    pub fn add_utah(
        &mut self,
        name: &str,
        nodes: &[u8],
        empty: &[u8],
        test: &[u8],
        truth: &[u8],
    ) -> Result<(), CoreError> {
        let nodes: Vec<Point> = only(&read_mat(nodes)?, "RFsensorLocsMt")?
            .numbers()?
            .as_chunks::<2>()
            .0
            .iter()
            .map(|p| (p[0], p[1]))
            .collect();
        let n = nodes.len();
        let mesh = Mesh::new(nodes, (0..n).flat_map(|a| (0..a).map(move |b| (a, b))));
        let empty = utah_series(empty, n)?;
        let truth = read_mat(truth)?;
        let mut people = Vec::new();
        while let Ok(x) = only(&truth, &format!("x_coord_t{}", people.len() + 1)) {
            let y = only(&truth, &format!("y_coord_t{}", people.len() + 1))?;
            let path = x.numbers()?.iter().zip(y.numbers()?);
            people.push(path.map(|(x, y)| (*x, *y)).collect());
        }
        if people.is_empty() {
            return Err(bad("no true positions"));
        }
        let test = utah_series(test, n)?;
        self.add(name, &mesh, &empty, test, people, None);
        self.add_empty(&mesh, empty);
        Ok(())
    }

    // ---- UWB RTI Experimental Dataset -----------------------------------------------------

    /// Read the UWB dataset: its packet tables of the empty room and of each scene.
    pub fn from_uwb(
        empty: &crate::field_rti::LinkFrames,
        scenes: &[(crate::field_rti::Scene, crate::field_rti::LinkFrames)],
    ) -> Self {
        // Four transmitters 1 m apart, opposite four receivers.
        let nodes = (0..8)
            .map(|i| (f64::from(i % 4), if i < 4 { 0.0 } else { 3.0 }))
            .collect();
        let pair = |link: usize| (link / 4, 4 + link % 4);
        let mesh = Mesh::new(nodes, (0..16).map(pair));
        let series = |frames: &crate::field_rti::LinkFrames| -> Vec<Series> {
            (0..16)
                .map(|link| Series {
                    nodes: pair(link),
                    dbm: frames.iter().map(|f| f[link]).collect(),
                })
                .collect()
        };
        let empty = series(empty);
        let mut out = Self::default();
        for (i, (scene, frames)) in scenes.iter().enumerate() {
            let people = scene.targets.iter().map(|p| vec![*p]).collect();
            out.add(&scene.id, &mesh, &empty, series(frames), people, Some(i));
        }
        out.add_empty(&mesh, empty);
        out
    }
}

// ---- University of Antwerp ----------------------------------------------------------------

/// Read `number,x,y` rows in centimeters.
pub fn parse_positions_cm(text: &str) -> Result<Vec<(usize, Point)>, CoreError> {
    text.lines()
        .skip(1)
        .filter(|l| !l.trim().is_empty())
        .map(|line| {
            let mut cols = line.split(',').map(str::trim);
            let number = cols.next().and_then(|v| v.parse().ok());
            let mut meters = || Some(cols.next()?.parse::<f64>().ok()? / 100.0);
            match (number, meters(), meters()) {
                (Some(n), Some(x), Some(y)) => Ok((n, (x, y))),
                _ => Err(bad(format!("bad position row '{line}'"))),
            }
        })
        .collect()
}

/// Read JSON lines of `node` and `rssi_values`. A cycle ends after the last node.
fn antwerp_series(text: &str, nodes: usize) -> Result<Vec<Series>, CoreError> {
    let mut cycles: Vec<Vec<f32>> = Vec::new();
    let mut now = vec![f32::NAN; nodes * nodes];
    for line in text.lines().filter(|l| !l.trim().is_empty()) {
        let row = Json::parse(line)?;
        let node = row.get("node").and_then(Json::num);
        let node = node
            .map(|v| v as usize)
            .filter(|n| *n < nodes)
            .ok_or_else(|| bad("a line names no known node"))?;
        let values = row
            .get("rssi_values")
            .and_then(Json::arr)
            .filter(|v| v.len() == nodes)
            .ok_or_else(|| bad("a line needs one value per node"))?;
        for (other, v) in values.iter().enumerate() {
            // Written without the minus sign. 0 stands for the node itself.
            now[node * nodes + other] = v.num().map_or(f32::NAN, |v| -v as f32);
        }
        if node == nodes - 1 {
            cycles.push(std::mem::replace(&mut now, vec![f32::NAN; nodes * nodes]));
        }
    }
    Ok((0..nodes * nodes)
        .filter(|i| i / nodes != i % nodes)
        .map(|i| Series {
            nodes: (i / nodes, i % nodes),
            dbm: cycles.iter().map(|c| c[i]).collect(),
        })
        .collect())
}

impl Dataset {
    /// Read recordings of one person, in one band, at every position: `(position, file)`.
    ///
    /// There is no recording of the empty room. The baseline of each link is its median over
    /// the *other* positions, where the person is mostly out of its way.
    pub fn add_antwerp(
        &mut self,
        name: &str,
        nodes: &[(usize, Point)],
        positions: &[(usize, Point)],
        files: &[(usize, String)],
    ) -> Result<(), CoreError> {
        if files.len() < 5 {
            return Err(bad("a baseline needs at least five positions"));
        }
        let n = nodes.len();
        if !nodes
            .iter()
            .enumerate()
            .all(|(i, (number, _))| i == *number)
        {
            return Err(bad("nodes must be numbered from 0"));
        }
        let mesh = Mesh::new(
            nodes.iter().map(|(_, p)| *p).collect(),
            (0..n).flat_map(|a| (0..a).map(move |b| (a, b))),
        );
        let mut read = Vec::new();
        for (position, text) in files {
            let place = positions.iter().find(|(k, _)| k == position);
            let (_, place) = place.ok_or_else(|| bad("unknown position"))?;
            let series = antwerp_series(text, n)?;
            let all = 0..cycles(&series);
            let level = baseline(&series, all.clone());
            read.push((*position, *place, mesh.noise(&series, all), level, series));
        }
        for i in 0..read.len() {
            let others = |pick: &dyn Fn(usize) -> Option<f32>| {
                median(
                    (0..read.len())
                        .filter(|j| *j != i)
                        .filter_map(pick)
                        .collect(),
                )
            };
            let level = (0..read[i].3.len()).map(|s| others(&|j| read[j].3[s]));
            let noise = (0..mesh.links.len()).map(|l| others(&|j| read[j].2[l]));
            let (position, place) = (read[i].0, read[i].1);
            self.recordings.push(Recording {
                name: name.to_owned(),
                mesh: mesh.clone(),
                baseline: level.collect(),
                noise: noise.collect(),
                series: read[i].4.clone(),
                people: vec![vec![place]],
                group: Some(position),
            });
        }
        Ok(())
    }
}

// ---- Scoring ------------------------------------------------------------------------------

/// How to run the test.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PeopleTest {
    /// Consecutive cycles averaged into one reading.
    pub average: usize,
    /// At most this many readings per recording, evenly spread.
    pub readings: usize,
}

/// What one method made of one reading.
#[derive(Debug, Clone, PartialEq)]
struct Outcome {
    people: usize,
    group: usize,
    /// Error and ring radius of each person that was paired with a true one, in meters.
    pairs: Vec<(f64, f64)>,
    found: usize,
}

/// The finder deciding the count itself, the finder told the count, and the older image solver.
const METHODS: [&str; 3] = [
    "People finder, count not given",
    "People finder, count given",
    "Image solver of v0.10",
];

/// Results on one dataset.
#[derive(Debug, Clone, PartialEq)]
pub struct PeopleReport {
    outcomes: [Vec<Outcome>; 3],
    /// Readings of an empty room, and how many showed a person: finder, image solver.
    pub empty: (usize, [usize; 2]),
}

/// Pair found people with true ones so that the total distance is smallest.
fn pair(found: &[Person], truth: &[Point]) -> Vec<(f64, f64)> {
    fn search(found: &[Person], truth: &mut Vec<Option<Point>>, spare: usize) -> Vec<(f64, f64)> {
        let Some((first, rest)) = found.split_first() else {
            return Vec::new();
        };
        let mut best: Option<Vec<(f64, f64)>> = None;
        let total = |p: &[(f64, f64)]| p.iter().map(|e| e.0).sum::<f64>();
        let mut keep = |pairs: Vec<(f64, f64)>| {
            if best.as_ref().is_none_or(|b| total(&pairs) < total(b)) {
                best = Some(pairs);
            }
        };
        for i in 0..truth.len() {
            if let Some((x, y)) = truth[i].take() {
                let mut pairs = vec![((first.x_m - x).hypot(first.y_m - y), first.ring_m)];
                pairs.extend(search(rest, truth, spare));
                truth[i] = Some((x, y));
                keep(pairs);
            }
        }
        if spare > 0 {
            keep(search(rest, truth, spare - 1));
        }
        best.unwrap_or_default()
    }
    let mut free = truth.iter().copied().map(Some).collect();
    search(found, &mut free, found.len().saturating_sub(truth.len()))
}

/// The older solver on the same mesh, for comparison.
struct ImageSolver {
    solver: RtiSolver,
    operator: crate::rti::NoiseOperator,
    /// Solver link of each mesh link.
    order: Vec<Option<usize>>,
    center: Point,
}

impl ImageSolver {
    fn new(mesh: &Mesh, noise: &[f32]) -> Result<Self, CoreError> {
        let (low, high) = mesh.corners();
        let center = ((low.0 + high.0) / 2.0, (low.1 + high.1) / 2.0);
        let (width, depth) = (high.0 - low.0, high.1 - low.1);
        let room = RtiRoomGeometry {
            width_m: width as f32,
            depth_m: depth as f32,
            partition_y_m: depth as f32,
            partition_loss_db: 0.0,
            ..RtiRoomGeometry::default()
        };
        let nodes = mesh.nodes.iter().enumerate();
        let nodes = nodes
            .map(|(id, p)| RtiNode {
                id,
                x_m: (p.0 - center.0) as f32,
                y_m: (p.1 - center.1) as f32,
                z_m: room.sensor_z_m,
            })
            .collect();
        let pixels = |m: f64| (m / 0.2).round() as usize;
        let solver = RtiSolver::build(room, nodes, pixels(width), pixels(depth), 0.14, 0.85, 0.22)?;
        let order: Vec<Option<usize>> =
            solver.links.iter().map(|l| mesh.link((l.a, l.b))).collect();
        // Links that were never measured get so much noise that they carry no weight.
        let std: Vec<f32> = order
            .iter()
            .map(|l| l.map_or(1e3, |l| noise[l]).min(1e3))
            .collect();
        Ok(Self {
            operator: solver.noise_operator(&std)?,
            solver,
            order,
            center,
        })
    }

    fn find(&self, losses: &[Option<f32>]) -> Vec<Person> {
        let deltas: Vec<f32> = self
            .order
            .iter()
            .map(|l| l.and_then(|l| losses[l]).unwrap_or(0.0))
            .collect();
        self.solver
            .hotspots_with(&self.operator, &deltas)
            .iter()
            .map(|h| Person {
                x_m: f64::from(h.x_m) + self.center.0,
                y_m: f64::from(h.y_m) + self.center.1,
                loss_db: f64::from(h.peak_attenuation),
                ring_m: f64::from(h.uncertainty_radius_m),
            })
            .collect()
    }
}

struct Solvers {
    finder: PersonFinder,
    image: ImageSolver,
    noise: Vec<f32>,
}

impl Solvers {
    fn new(mesh: &Mesh, noise: &[Option<f32>], average: usize) -> Result<Self, CoreError> {
        let (low, high) = mesh.corners();
        // A link that was never heard in the empty room cannot be used.
        let noise: Vec<f32> = noise
            .iter()
            .map(|n| n.map_or(f32::INFINITY, |n| n / (average as f32).sqrt()))
            .collect();
        Ok(Self {
            finder: PersonFinder::new(&mesh.nodes, &mesh.links, low, high, STEP_M)?,
            image: ImageSolver::new(mesh, &noise)?,
            noise,
        })
    }
}

/// Start cycles of the readings to use.
fn starts(cycles: usize, test: PeopleTest) -> Vec<usize> {
    let blocks = cycles / test.average.max(1);
    let n = blocks.min(test.readings);
    (0..n)
        .map(|i| i * blocks / n * test.average.max(1))
        .collect()
}

fn run_recording(
    index: usize,
    r: &Recording,
    test: PeopleTest,
) -> Result<[Vec<Outcome>; 3], CoreError> {
    let solvers = Solvers::new(&r.mesh, &r.noise, test.average)?;
    let steps = cycles(&r.series);
    let mut out = [Vec::new(), Vec::new(), Vec::new()];
    for at in starts(steps, test) {
        let losses = r.mesh.losses(&r.series, &r.baseline, at..at + test.average);
        // A person without a valid position at this moment is not in the room.
        let truth: Vec<Point> = r
            .people
            .iter()
            .filter_map(|p| p.get(at).or_else(|| p.first().filter(|_| p.len() == 1)))
            .filter(|p| p.0.is_finite() && p.1.is_finite())
            .copied()
            .collect();
        let group = r.group.unwrap_or(index * PARTS + at * PARTS / steps);
        let mut image = solvers.image.find(&losses);
        let extra = image.len();
        image.truncate(truth.len());
        let found = [
            solvers.finder.find(&losses, &solvers.noise)?,
            solvers
                .finder
                .find_exactly(&losses, &solvers.noise, truth.len())?,
            image,
        ];
        for (k, people) in found.iter().enumerate() {
            out[k].push(Outcome {
                people: truth.len(),
                group,
                pairs: pair(people, &truth),
                found: if k == 2 { extra } else { people.len() },
            });
        }
    }
    Ok(out)
}

/// Learn the empty room from the first half of its recording, then look for people in the rest.
fn run_empty(r: &EmptyRoom, test: PeopleTest) -> Result<(usize, [usize; 2]), CoreError> {
    let all = cycles(&r.series);
    let half = all / 2;
    let base = baseline(&r.series, 0..half);
    let noise = r.mesh.noise(&r.series, 0..half);
    let solvers = Solvers::new(&r.mesh, &noise, test.average)?;
    let (mut n, mut shown) = (0, [0; 2]);
    let every = PeopleTest {
        readings: usize::MAX,
        ..test
    };
    for at in starts(all - half, every) {
        let cycles = half + at..half + at + test.average;
        let losses = r.mesh.losses(&r.series, &base, cycles);
        n += 1;
        let found = solvers.finder.find(&losses, &solvers.noise)?;
        shown[0] += usize::from(!found.is_empty());
        shown[1] += usize::from(!solvers.image.find(&losses).is_empty());
    }
    Ok((n, shown))
}

impl Dataset {
    /// Run every method on every recording.
    pub fn run(&self, test: PeopleTest) -> Result<PeopleReport, CoreError> {
        if test.average == 0 || test.readings == 0 {
            return Err(bad("averages and readings must be at least 1"));
        }
        let threads = std::thread::available_parallelism().map_or(1, |n| n.get().min(8));
        let next = std::sync::atomic::AtomicUsize::new(0);
        let work = || {
            let mut done = Vec::new();
            loop {
                let i = next.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                let Some(r) = self.recordings.get(i) else {
                    return done;
                };
                done.push((i, run_recording(i, r, test)));
            }
        };
        let mut parts: Vec<_> = std::thread::scope(|s| {
            let handles: Vec<_> = (0..threads).map(|_| s.spawn(work)).collect();
            handles
                .into_iter()
                .flat_map(|h| h.join().ok())
                .flatten()
                .collect()
        });
        if parts.len() != self.recordings.len() {
            return Err(bad("a worker stopped early"));
        }
        parts.sort_by_key(|(i, _)| *i);
        let mut report = PeopleReport {
            outcomes: [Vec::new(), Vec::new(), Vec::new()],
            empty: (0, [0; 2]),
        };
        for (_, part) in parts {
            for (all, new) in report.outcomes.iter_mut().zip(part?) {
                all.extend(new);
            }
        }
        for r in &self.empty {
            let (n, shown) = run_empty(r, test)?;
            report.empty.0 += n;
            report.empty.1[0] += shown[0];
            report.empty.1[1] += shown[1];
        }
        Ok(report)
    }
}

/// Share of paired people inside their ring, with a 95% interval that resamples whole groups.
fn coverage(outcomes: &[&Outcome]) -> Option<(f64, f64, f64)> {
    let mut groups: Vec<(usize, f64, f64)> = Vec::new();
    for o in outcomes {
        let inside = o.pairs.iter().filter(|(e, ring)| e <= ring).count() as f64;
        match groups.iter_mut().find(|g| g.0 == o.group) {
            Some(g) => {
                g.1 += inside;
                g.2 += o.pairs.len() as f64;
            }
            None => groups.push((o.group, inside, o.pairs.len() as f64)),
        }
    }
    let share = |g: &mut dyn Iterator<Item = (usize, f64, f64)>| {
        let (inside, all) = g.fold((0.0, 0.0), |s, g| (s.0 + g.1, s.1 + g.2));
        if all > 0.0 { inside / all } else { 1.0 }
    };
    if groups.iter().all(|g| g.2 == 0.0) {
        return None;
    }
    let mut normal = Normal(0x5EEF_1DAD);
    let mut resampled: Vec<f64> = (0..RESAMPLES)
        .map(|_| {
            share(&mut (0..groups.len()).map(|_| {
                let pick = normal.uniform() * groups.len() as f64;
                groups[(pick as usize).min(groups.len() - 1)]
            }))
        })
        .collect();
    resampled.sort_by(f64::total_cmp);
    Some((
        share(&mut groups.iter().copied()),
        resampled[RESAMPLES / 40],
        resampled[RESAMPLES - 1 - RESAMPLES / 40],
    ))
}

/// Gate evaluation for one person count (`1`, `2`, or `3` people) under the section 7 rules.
#[derive(Debug, Clone, PartialEq)]
pub struct RingCountGate {
    /// True person count evaluated in this stratum.
    pub people: usize,
    /// Number of scored readings in this stratum.
    pub readings: usize,
    /// Point estimate of paired true positions lying inside their reported ring.
    pub coverage: Option<f64>,
    /// Lower 95% group-resampled confidence interval bound on coverage.
    pub ci_95_low: Option<f64>,
    /// Upper 95% group-resampled confidence interval bound on coverage.
    pub ci_95_high: Option<f64>,
    /// Median reported ring radius in meters.
    pub median_ring_m: Option<f64>,
    /// Whether this person count met every pre-registered coverage and ring-size goal.
    pub passed: bool,
    /// Human-readable reason when `passed` is `false`.
    pub failure_reason: Option<String>,
}

/// Complete pre-registered sealed-test verdict for RTI uncertainty ring calibration (#8).
#[derive(Debug, Clone, PartialEq)]
pub struct RingCalibrationVerdict {
    /// Separate gate outcomes for 1, 2, and 3 people.
    pub per_count: Vec<RingCountGate>,
    /// Number of empty-room readings evaluated (must be `> 0` to pass).
    pub empty_readings: usize,
    /// Empty-room readings where the people finder falsely reported at least one person.
    pub empty_false_people: usize,
    /// Whether the empty-room gate (`empty_readings > 0` and rate `<= 1%`) passed.
    pub empty_gate_passed: bool,
    /// Whether every person-count gate (1, 2, 3) and the empty-room gate passed.
    pub all_gates_passed: bool,
    /// Always `true` unless `all_gates_passed` holds on an unseen real-room field dataset.
    pub rings_remain_uncalibrated: bool,
    /// One-line summary explaining the calibration decision.
    pub summary: String,
}

impl PeopleReport {
    /// Evaluate the pre-registered Issue #8 ring calibration gates on method 0 (`People finder,
    /// count not given`).
    ///
    /// Pass `unseen_field_dataset = false` for synthetic or already-seen design datasets; rings
    /// always remain labelled uncalibrated unless every gate passes on an unseen real-room dataset
    /// that includes an empty-room recording.
    #[must_use]
    pub fn evaluate_ring_gates(&self, unseen_field_dataset: bool) -> RingCalibrationVerdict {
        let outcomes = &self.outcomes[0];
        let mut per_count = Vec::with_capacity(3);
        let mut reasons: Vec<String> = Vec::new();

        for people in 1..=3 {
            let of: Vec<&Outcome> = outcomes.iter().filter(|o| o.people == people).collect();
            let readings = of.len();
            if readings == 0 {
                let reason = format!("no {people}-person readings present");
                reasons.push(reason.clone());
                per_count.push(RingCountGate {
                    people,
                    readings: 0,
                    coverage: None,
                    ci_95_low: None,
                    ci_95_high: None,
                    median_ring_m: None,
                    passed: false,
                    failure_reason: Some(reason),
                });
                continue;
            }
            let pairs: Vec<(f64, f64)> = of.iter().flat_map(|o| o.pairs.iter().copied()).collect();
            let mut ring_vals: Vec<f64> = pairs.iter().map(|p| p.1).collect();
            ring_vals.sort_by(f64::total_cmp);
            let median_ring_m = ring_vals.get(ring_vals.len() / 2).copied();
            let cov = coverage(&of);

            let (passed, failure_reason) = match (cov, median_ring_m) {
                (Some((c, _lo, hi)), Some(med)) => {
                    if c < RING_GOAL_POINT_COVERAGE {
                        (
                            false,
                            Some(format!(
                                "{people}-person coverage {:.1}% < {:.0}%",
                                c * 100.0,
                                RING_GOAL_POINT_COVERAGE * 100.0
                            )),
                        )
                    } else if hi < RING_GOAL_CI_UPPER_COVERAGE {
                        (
                            false,
                            Some(format!(
                                "{people}-person 95% CI upper {:.1}% < {:.0}%",
                                hi * 100.0,
                                RING_GOAL_CI_UPPER_COVERAGE * 100.0
                            )),
                        )
                    } else if med > RING_GOAL_MAX_MEDIAN_M {
                        (
                            false,
                            Some(format!(
                                "{people}-person median ring {:.2} m > {:.1} m",
                                med, RING_GOAL_MAX_MEDIAN_M
                            )),
                        )
                    } else {
                        (true, None)
                    }
                }
                _ => (
                    false,
                    Some(format!(
                        "{people}-person readings produced no paired detections"
                    )),
                ),
            };
            if let Some(ref r) = failure_reason {
                reasons.push(r.clone());
            }
            per_count.push(RingCountGate {
                people,
                readings,
                coverage: cov.map(|v| v.0),
                ci_95_low: cov.map(|v| v.1),
                ci_95_high: cov.map(|v| v.2),
                median_ring_m,
                passed,
                failure_reason,
            });
        }

        let (empty_readings, [empty_false_people, _]) = self.empty;
        let empty_gate_passed = if empty_readings == 0 {
            reasons.push("missing required empty-room recording".to_owned());
            false
        } else if (empty_false_people as f64 / empty_readings as f64) > RING_GOAL_MAX_EMPTY_RATE {
            reasons.push(format!(
                "empty-room false people {empty_false_people}/{empty_readings} exceeds 1%"
            ));
            false
        } else {
            true
        };

        let all_gates_passed = empty_gate_passed && per_count.iter().all(|g| g.passed);
        let rings_remain_uncalibrated = !(all_gates_passed && unseen_field_dataset);
        let summary = if !all_gates_passed {
            format!(
                "RINGS REMAIN UNCALIBRATED (failed gates: {})",
                reasons.join("; ")
            )
        } else if !unseen_field_dataset {
            "REHEARSAL PASS ONLY (synthetic/seen data): rings remain uncalibrated until verified on an unseen field dataset".to_owned()
        } else {
            "PASS: 1, 2, and 3-person ring coverage, median radius <= 1.0 m, and empty-room false rate <= 1% met".to_owned()
        };

        RingCalibrationVerdict {
            per_count,
            empty_readings,
            empty_false_people,
            empty_gate_passed,
            all_gates_passed,
            rings_remain_uncalibrated,
            summary,
        }
    }

    /// Format as text.
    #[must_use]
    pub fn format_text(&self) -> String {
        let mut s = String::new();
        for (name, outcomes) in METHODS.iter().zip(&self.outcomes) {
            let _ = writeln!(
                s,
                "\n{name}\n  PEOPLE  READINGS  COUNT RIGHT  FEWER  MORE  MEDIAN    RMSE  WITHIN 1 M  \
                 IN RING (95% INTERVAL)  RING"
            );
            let mut sizes: Vec<usize> = outcomes.iter().map(|o| o.people).collect();
            sizes.sort_unstable();
            sizes.dedup();
            for people in sizes {
                let of: Vec<&Outcome> = outcomes.iter().filter(|o| o.people == people).collect();
                let share = |n: usize, of: usize| 100.0 * n as f64 / of.max(1) as f64;
                let count =
                    |f: fn(&Outcome) -> bool| share(of.iter().filter(|o| f(o)).count(), of.len());
                let pairs: Vec<(f64, f64)> =
                    of.iter().flat_map(|o| o.pairs.iter().copied()).collect();
                let middle = |pick: fn(&(f64, f64)) -> f64| {
                    let mut v: Vec<f64> = pairs.iter().map(pick).collect();
                    v.sort_by(f64::total_cmp);
                    v.get(v.len() / 2).copied().unwrap_or(f64::NAN)
                };
                let square: f64 = pairs.iter().map(|(e, _)| e * e).sum();
                let ring = coverage(&of).map_or_else(
                    || "n/a".to_owned(),
                    |(c, low, high)| {
                        format!(
                            "{:.1}% ({:.1} to {:.1})",
                            c * 100.0,
                            low * 100.0,
                            high * 100.0
                        )
                    },
                );
                let near = pairs.iter().filter(|(e, _)| *e <= 1.0).count();
                let _ = writeln!(
                    s,
                    "  {people:>6}  {:>8}  {:>10.1}%  {:>4.0}%  {:>3.0}%  {:>4.2} m  {:>4.2} m  \
                     {:>9.1}%  {ring:>22}  {:.2} m",
                    of.len(),
                    count(|o| o.found == o.people),
                    count(|o| o.found < o.people),
                    count(|o| o.found > o.people),
                    middle(|p| p.0),
                    (square / pairs.len().max(1) as f64).sqrt(),
                    share(near, people * of.len()),
                    middle(|p| p.1),
                );
            }
        }
        let (n, [finder, image]) = self.empty;
        if n > 0 {
            let _ = writeln!(
                s,
                "\nEmpty room, {n} readings: {finder} show a person (people finder), {image} (image solver)"
            );
        } else {
            s.push_str("\nThis dataset has no recording of the empty room.\n");
        }
        let verdict = self.evaluate_ring_gates(false);
        let _ = writeln!(s, "Ring calibration check: {}", verdict.summary);
        s
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;

    /// Twelve nodes around a 4 x 4 m square, in centimeters.
    fn nodes() -> Vec<(usize, Point)> {
        let text = "nr,x,y\r\n0,0,0\r\n1,133,0\r\n2,267,0\r\n3,400,0\r\n4,400,133\r\n5,400,267\r\n\
                    6,400,400\r\n7,267,400\r\n8,133,400\r\n9,0,400\r\n10,0,267\r\n11,0,133\r\n";
        parse_positions_cm(text).unwrap()
    }

    /// JSON lines of a person at `place`, who costs 8 dB on every link through them.
    fn recording(place: Point, normal: &mut Normal) -> String {
        let nodes = nodes();
        let mut text = String::new();
        for _ in 0..6 {
            for (a, p) in &nodes {
                let values: Vec<String> = nodes
                    .iter()
                    .map(|(b, q)| {
                        if a == b {
                            return "0".to_owned();
                        }
                        let leg = |u: &Point, v: &Point| (u.0 - v.0).hypot(u.1 - v.1);
                        let excess = leg(p, &place) + leg(&place, q) - leg(p, q);
                        let loss = 8.0 * (-excess / 0.1).exp() as f32;
                        format!("{:.0}", 60.0 + loss + 0.5 * normal.next())
                    })
                    .collect();
                let _ = writeln!(
                    text,
                    "{{\"node\": {a}, \"rssi_values\": [{}]}}",
                    values.join(",")
                );
            }
        }
        text
    }

    #[test]
    fn a_person_is_found_without_an_empty_room() {
        let spots = "nr,x,y\n1,100,100\n2,300,100\n3,200,200\n4,100,300\n5,300,300\n";
        let spots = parse_positions_cm(spots).unwrap();
        let mut normal = Normal(5);
        let files: Vec<(usize, String)> = spots
            .iter()
            .map(|(k, p)| (*k, recording(*p, &mut normal)))
            .collect();
        let mut data = Dataset::default();
        data.add_antwerp("868_p1_10s", &nodes(), &spots, &files)
            .unwrap();
        let test = PeopleTest {
            average: 1,
            readings: 3,
        };
        let report = data.run(test).unwrap();
        let outcomes = &report.outcomes[0];
        assert_eq!(outcomes.len(), 15);
        let near = outcomes
            .iter()
            .filter(|o| o.found == 1 && o.pairs[0].0 < 0.4)
            .count();
        assert!(near >= 13, "{near} of 15");
        let text = report.format_text();
        assert!(text.contains("no recording of the empty room"), "{text}");

        assert!(
            data.add_antwerp("x", &nodes(), &spots, &files[..2])
                .is_err()
        );
        let mut wrong = files.clone();
        wrong[0].1 = "{\"node\": 40, \"rssi_values\": []}".to_owned();
        assert!(data.add_antwerp("x", &nodes(), &spots, &wrong).is_err());
        assert!(parse_positions_cm("h\n1,2\n").is_err());
    }

    #[test]
    fn people_are_paired_with_the_smallest_total_distance() {
        let person = |x_m: f64| Person {
            x_m,
            y_m: 0.0,
            loss_db: 5.0,
            ring_m: 0.5,
        };
        let found = [person(1.0), person(9.0), person(2.1)];
        let pairs = pair(&found, &[(2.0, 0.0), (1.1, 0.0)]);
        let errors: Vec<f64> = pairs.iter().map(|p| (p.0 * 10.0).round() / 10.0).collect();
        assert_eq!(errors, [0.1, 0.1]);
        assert_eq!(pair(&found[..1], &[(2.0, 0.0), (1.1, 0.0)]).len(), 1);
        assert_eq!(pair(&[], &[(2.0, 0.0)]), []);
    }

    #[test]
    fn values_that_were_not_received_are_left_out() {
        let mesh = Mesh::new(
            vec![(0.0, 0.0), (0.0, 3.0), (0.1, 0.0)],
            [(0, 1), (1, 0), (0, 2), (1, 2)].into_iter(),
        );
        assert_eq!(mesh.links, [(0, 1), (1, 2)]); // 10 cm is too short
        let one = |nodes, dbm: &[f32]| Series {
            nodes,
            dbm: dbm.to_vec(),
        };
        let empty = [
            one((0, 1), &[-50.0, 127.0, -52.0]),
            one((1, 0), &[f32::NAN; 3]),
            one((2, 1), &[-60.0; 3]),
        ];
        let base = baseline(&empty, 0..3);
        assert_eq!(base, [Some(-51.0), None, Some(-60.0)]);
        let test = [
            one((0, 1), &[-57.0]),
            one((1, 0), &[-10.0]),
            one((2, 1), &[0.0]),
        ];
        assert_eq!(mesh.losses(&test, &base, 0..1), [Some(6.0), None]);
    }

    #[test]
    fn the_interval_resamples_whole_groups() {
        let outcome = |group: usize, error: f64| Outcome {
            people: 1,
            group,
            pairs: vec![(error, 0.5)],
            found: 1,
        };
        // Ten groups, each entirely right or wrong: ten facts, not a thousand.
        let all: Vec<Outcome> = (0..1000)
            .map(|i| outcome(i % 10, if i % 10 == 0 { 0.9 } else { 0.1 }))
            .collect();
        let (share, low, high) = coverage(&all.iter().collect::<Vec<_>>()).unwrap();
        assert!((share - 0.9).abs() < 1e-9);
        assert!(low <= 0.71 && high >= 0.99, "{low} {high}");
        assert_eq!(coverage(&[]), None);
    }

    #[test]
    fn ring_calibration_verdict_requires_empty_room_and_all_counts_1_to_3() {
        let make = |people: usize, group: usize, error: f64, ring: f64| Outcome {
            people,
            group,
            pairs: vec![(error, ring); people],
            found: people,
        };
        let mut good_outcomes = Vec::new();
        for people in 1..=3 {
            for g in 0..10 {
                let err = if g == 0 { 0.85 } else { 0.25 };
                good_outcomes.push(make(people, g, err, 0.70));
            }
        }

        // 1. Missing empty-room recording must fail and keep rings uncalibrated.
        let no_empty = PeopleReport {
            outcomes: [good_outcomes.clone(), Vec::new(), Vec::new()],
            empty: (0, [0, 0]),
        };
        let v_no_empty = no_empty.evaluate_ring_gates(true);
        assert!(!v_no_empty.empty_gate_passed);
        assert!(!v_no_empty.all_gates_passed);
        assert!(v_no_empty.rings_remain_uncalibrated);

        // 2. All gates pass on synthetic rehearsal, yet rings STILL stay uncalibrated.
        let full = PeopleReport {
            outcomes: [good_outcomes.clone(), Vec::new(), Vec::new()],
            empty: (150, [0, 0]),
        };
        let v_synth = full.evaluate_ring_gates(false);
        assert!(v_synth.all_gates_passed, "{}", v_synth.summary);
        assert!(v_synth.rings_remain_uncalibrated);

        // 3. Only an unseen field dataset passing all gates clears calibration.
        let v_unseen = full.evaluate_ring_gates(true);
        assert!(v_unseen.all_gates_passed);
        assert!(!v_unseen.rings_remain_uncalibrated);

        // 4. Oversized ring (> 1.0 m median) or low 1-person coverage fails closed.
        let oversized = PeopleReport {
            outcomes: [
                good_outcomes
                    .iter()
                    .map(|o| Outcome {
                        pairs: o
                            .pairs
                            .iter()
                            .map(|&(e, r)| (e, if o.people == 1 { 1.15 } else { r }))
                            .collect(),
                        ..o.clone()
                    })
                    .collect(),
                Vec::new(),
                Vec::new(),
            ],
            empty: (150, [0, 0]),
        };
        let v_big = oversized.evaluate_ring_gates(true);
        assert!(!v_big.all_gates_passed);
        assert!(v_big.rings_remain_uncalibrated);
        assert!(!v_big.per_count[0].passed);
        assert!(v_big.per_count[1].passed);
        assert!(v_big.per_count[2].passed);
    }
}
