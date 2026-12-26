//! The prime tower: how big Orca will make it, and where it goes.
//!
//! Orca prints one beside the objects when a plate uses several filaments, at the project's
//! `wipe_tower_x`/`_y`. It only moves it when it's off the bed, and says nothing when it stands in an
//! object. So its place is decided here, or by the user in the plate editor. The size is Orca's own
//! estimate (2.5.1 `GCode/WipeTowerEstimate.cpp`), which it also places the tower by.
//!
//! The editor needs the size as objects come and go, so it is worked out once as a table by number of
//! filaments and height ([`Tower::sizes`]); everything here looks it up there too.

use serde::Serialize;
use serde_json::Value;

use crate::layout::{Bed, Fit, Footprint, P2, Placed, arranged, fit, touches};
use crate::library::{Library, Profile, list};
use crate::project::{Plate, Project};

/// Heights in the table, in mm. Sizes grow slowly with height, so the next step up is close.
const STEP: f64 = 5.0;
/// Space Orca insists on between the brim and the edge of the bed.
const MARGIN: f64 = 1.0;
/// Space left to objects, and to the edge, when we choose the place (objects may have a brim).
const GAP: f64 = 3.0;
/// Orca's default place.
const DEFAULT_AT: P2 = [15.0, 220.0];

/// The prime tower of a project on a machine.
#[derive(Debug, Clone, Default, Serialize)]
pub struct Tower {
    /// `[width, depth, brim]` by filaments used (from 1), then by height in steps of [`STEP`]. A
    /// width of 0 means no tower; an empty table that there never is one.
    pub sizes: Vec<Vec<[f64; 3]>>,
    pub step: f64,
    /// Degrees, about its corner.
    pub angle: f64,
    /// Not with more than one object: they're printed one after the other.
    pub alone: bool,
    /// Printed by this filament, on top of those in use.
    pub filament: Option<u32>,
    /// Where it may stand, brim included.
    pub area: (P2, P2),
}

/// A project's settings with the machine's over them, as Orca merges them. What a project doesn't
/// say (it's older than the setting) comes from the system process it's based on.
struct Config<'a> {
    project: &'a Profile,
    machine: &'a Profile,
    base: Option<Profile>,
}

impl Config<'_> {
    fn get(&self, key: &str) -> Option<&Value> {
        self.machine
            .get(key)
            .or_else(|| self.project.get(key))
            .or_else(|| self.base.as_ref()?.get(key))
    }

    fn list(&self, key: &str) -> Vec<f64> {
        match self.get(key) {
            Some(Value::Array(a)) => a.iter().filter_map(number).collect(),
            Some(v) => number(v).into_iter().collect(),
            None => Vec::new(),
        }
    }

    fn num(&self, key: &str, default: f64) -> f64 {
        self.list(key).first().copied().unwrap_or(default)
    }

    fn on(&self, key: &str, default: bool) -> bool {
        self.num(key, f64::from(u8::from(default))) != 0.0
    }

    fn text(&self, key: &str) -> &str {
        match self.get(key) {
            Some(Value::Array(a)) => a.first().and_then(Value::as_str),
            v => v.and_then(Value::as_str),
        }
        .unwrap_or_default()
    }
}

/// `"45"`, `45`, `"150%"` or `true`.
fn number(v: &Value) -> Option<f64> {
    match v {
        Value::String(s) => s.trim().trim_end_matches('%').parse().ok(),
        Value::Bool(b) => Some(f64::from(u8::from(*b))),
        v => v.as_f64(),
    }
    .filter(|n: &f64| n.is_finite())
}

/// How deep a tower must be to stand, by its height (`WipeTower::min_depth_per_height`).
fn min_depth(height: f64) -> f64 {
    const BY_HEIGHT: [(f64, f64); 4] = [(5.0, 5.0), (100.0, 20.0), (250.0, 40.0), (350.0, 60.0)];
    if height <= BY_HEIGHT[0].0 {
        return BY_HEIGHT[0].1;
    }
    for w in BY_HEIGHT.windows(2) {
        let ((h0, d0), (h1, d1)) = (w[0], w[1]);
        if height <= h1 {
            return d0 + (height - h0) / (h1 - h0) * (d1 - d0);
        }
    }
    BY_HEIGHT[3].1
}

/// A tower with rib walls is square, with its ribs sticking out of the corners.
fn rib_side(width: f64, depth: f64, rib_width: f64, extra: f64, height: f64) -> f64 {
    let diagonal = width.hypot(depth);
    let mut rib = diagonal;
    if depth + 1e-4 < min_depth(height) {
        rib = rib.max(min_depth(height) * 2f64.sqrt());
    }
    rib = diagonal.max(rib + extra);
    let rib_w = rib_width.min(width.min(depth) / 2.0);
    width.max(depth) + 2.0 * ((rib - diagonal) / 2.0 + rib_w / 2.0) / 2f64.sqrt()
}

/// What the size depends on besides filaments and height.
struct Rules {
    type1: bool,
    width: f64,
    layer: f64,
    first_layer: f64,
    nozzle: f64,
    nozzles: usize,
    spacing: f64,
    rib: Option<(f64, f64)>,
    cone: f64,
    brim: f64,
    /// Printed even when nothing changes (smooth timelapse).
    always: bool,
    /// mm³ per change (type 2).
    prime: f64,
    /// The usual worst change when it purges the old colour out on the tower.
    flush: Option<f64>,
    /// mm³ after changing to each filament, most first, and whether they all share a block (type 1).
    purges: Vec<f64>,
    one_block: bool,
}

impl Rules {
    fn read(c: &Config<'_>, layer: f64, used: &[u32]) -> Self {
        let type1 = c.text("printer_model").starts_with("Bambu Lab") || c.text("wipe_tower_type") == "type1";
        let nozzles = c.list("nozzle_diameter");
        let first_layer = c.num("initial_layer_print_height", 0.0);
        let at = |list: &[f64], id: u32, default: f64| {
            let i = id.saturating_sub(1) as usize;
            list.get(i).or(list.first()).copied().unwrap_or(default)
        };
        let prime = c.num("prime_volume", 45.0);
        let (volumes, kinds) = (
            c.list("filament_prime_volume"),
            c.list("filament_adhesiveness_category"),
        );
        let saving = c.text("prime_volume_mode").eq_ignore_ascii_case("saving");
        let mut purges: Vec<f64> = used
            .iter()
            .map(|id| if saving { 15.0 } else { at(&volumes, *id, prime) })
            .collect();
        purges.sort_by(|a, b| b.total_cmp(a));
        let kind = |id: &u32| at(&kinds, *id, 0.0);
        let mut rules = Self {
            type1,
            width: c.num("prime_tower_width", 60.0),
            layer: if first_layer > 1e-4 {
                layer.min(first_layer)
            } else {
                layer
            },
            first_layer: if first_layer > 1e-4 { first_layer } else { layer },
            nozzle: at(&nozzles, 1, 0.4),
            nozzles: nozzles.len().max(1),
            spacing: if type1 {
                c.num("prime_tower_infill_gap", 150.0) / 100.0
            } else {
                c.num("wipe_tower_extra_spacing", 100.0) / 100.0
            },
            rib: matches!(c.text("wipe_tower_wall_type"), "rib" | "").then(|| {
                (
                    c.num("wipe_tower_rib_width", 8.0),
                    c.num("wipe_tower_extra_rib_length", 0.0),
                )
            }),
            cone: if !type1 && c.text("wipe_tower_wall_type") == "cone" {
                c.num("wipe_tower_cone_angle", 30.0)
            } else {
                0.0
            },
            brim: c.num("prime_tower_brim_width", 3.0),
            always: c.num("timelapse_type", 0.0) == 1.0,
            prime,
            flush: None,
            one_block: used.windows(2).all(|w| kind(&w[0]) == kind(&w[1])),
            purges,
        };
        if c.on("purge_in_prime_tower", true) && c.on("single_extruder_multi_material", true) {
            rules.flush = Some(flush(c, rules.nozzles));
        }
        rules
    }

    /// `estimate_tower_blocks_depth` for the `n` biggest purges.
    fn blocks(&self, n: usize, width: f64) -> f64 {
        let pw = self.nozzle * 1.25;
        let line = width - 2.0 * pw;
        if line <= 1e-4 {
            return 0.0;
        }
        let area = self.layer * (pw - self.layer * (1.0 - std::f64::consts::FRAC_PI_4));
        let depth = |v: &f64| (v / area / line).ceil() * pw * self.spacing;
        let depths: Vec<f64> = self.purges.iter().take(n).map(depth).collect();
        let spared = if self.one_block {
            depths.iter().copied().fold(f64::INFINITY, f64::min)
        } else {
            0.0
        };
        pw + depths.iter().sum::<f64>() - spared
    }

    /// `[width, depth, brim]` for `n` filaments and the tallest object's height.
    fn size(&self, n: usize, height: f64) -> [f64; 3] {
        let changes = n > 1;
        if n == 0 || (!changes && !self.always) || self.layer < 1e-4 || self.width < 1.0 {
            return [0.0; 3];
        }
        let idle = min_depth(height);
        let mut volume = match (changes, self.nozzles) {
            (false, _) => 0.0,
            (true, 2) => self.prime * n as f64,
            (true, _) => self.prime * (n - 1) as f64,
        };
        if let Some(each) = self.flush {
            volume = each * 0.6 * n as f64;
        }
        let pw = self.nozzle * 1.25;
        // For type 2 Orca's estimate is too small from three filaments on, because every change also
        // rams and starts on a new line: about three lines more, measured (and half a line to spare). Then it's this deep, by width:
        // `lines[0] / width + lines[1]`.
        let each = (n - 1) as f64 * pw * if self.flush.is_some() { 1.0 } else { self.spacing };
        let bead = self.layer * (pw - self.layer * (1.0 - std::f64::consts::FRAC_PI_4));
        let lines = [each * self.flush.unwrap_or(self.prime) / bead, each * 3.5];
        let purging = self.type1 && changes;
        let [w, d] = if let Some((rib, extra)) = self.rib {
            let side = if purging {
                let square = ((self.blocks(n, self.width) * self.width).sqrt() / pw).ceil() * pw;
                rib_side(square, self.blocks(n, square), rib, extra, height)
            } else {
                let square = if !self.type1 && volume > 1e-4 {
                    let real = (lines[1] + (lines[1] * lines[1] + 4.0 * lines[0]).sqrt()) / 2.0;
                    (volume / self.layer * self.spacing)
                        .sqrt()
                        .max(if changes { real } else { 0.0 })
                } else {
                    idle
                };
                rib_side(square, square, rib, extra, height)
            };
            [side, side]
        } else if self.type1 {
            let d = if purging {
                (idle + pw).max(self.blocks(n, self.width))
            } else {
                idle
            };
            [self.width, d]
        } else {
            // The flush volumes already hold the spacing between wipes.
            let spacing = if self.flush.is_some() { 1.0 } else { self.spacing };
            let depth = volume / (self.layer * self.width) * spacing;
            [self.width, idle.max(depth).max(lines[0] / self.width + lines[1])]
        };

        let mut brim = if self.brim < 0.0 {
            (height / 100.0).min(1.0) * 8.0
        } else {
            self.brim
        };
        let loop_width = pw - self.first_layer * (1.0 - std::f64::consts::FRAC_PI_4);
        if brim > 0.0 && loop_width > 1e-4 {
            brim = ((brim + loop_width / 2.0) / loop_width).floor() * loop_width
                + if self.type1 { loop_width / 2.0 } else { 0.0 };
        }
        [w, d, brim + self.bulge(w, d, height)]
    }

    /// How far a cone at its foot sticks out of the box.
    fn bulge(&self, w: f64, d: f64, height: f64) -> f64 {
        if self.cone <= 0.0 {
            return 0.0;
        }
        let r = (self.cone.to_radians() / 2.0).tan() * height;
        let half = 0.66 * w / 2.0;
        let diagonal = half.hypot(d / 2.0);
        let mut scale = 1.0;
        if r > diagonal {
            let tan = d / (2.0 * half);
            let t = (r - diagonal) * 0.5 * d / diagonal;
            scale = (half + t / tan + t * tan) / half;
        }
        (r / scale - w / 2.0).max(r - d / 2.0).max(0.0)
    }
}

/// mm³ purged by a change, for the average filament's worst one (`estimate_semm_flush_volume`).
fn flush(c: &Config<'_>, nozzles: usize) -> f64 {
    let raw = c.list("flush_volumes_matrix");
    let scales = c.list("flush_multiplier");
    // One filaments × filaments block per nozzle, unless saved for another number of nozzles.
    let side = |blocks: usize| ((raw.len() / blocks.max(1)) as f64).sqrt() as usize;
    let blocks = if side(nozzles).pow(2) * nozzles == raw.len() {
        nozzles
    } else {
        1
    };
    let n = side(blocks);
    if n == 0 {
        // Orca then works them out from the colours; this is a big one.
        return 200.0;
    }
    let most = |from: usize| -> f64 {
        (0..blocks)
            .flat_map(|b| {
                let scale = scales.get(b).or(scales.first()).copied().unwrap_or(0.3);
                raw[(b * n + from) * n..][..n].iter().map(move |v| v * scale)
            })
            .fold(0.0, f64::max)
    };
    (0..n).map(most).sum::<f64>() / n as f64
}

impl Tower {
    pub fn new(project: &Project, machine: &Profile, bed: &Bed, library: &Library) -> Self {
        let c = Config {
            project: &project.config,
            machine,
            base: ["inherits_group", "print_settings_id"]
                .into_iter()
                .filter_map(|key| list(&project.config, key).into_iter().next())
                .find(|n| !n.is_empty())
                .and_then(|n| library.process(&n)),
        };
        if !c.on("enable_prime_tower", false)
            || c.on("belt_printer", false)
            // One filament, or a vase, with nothing else that wants one.
            || (c.on("spiral_mode", false) && c.num("timelapse_type", 0.0) != 1.0)
        {
            return Self::default();
        }
        let mut used: Vec<u32> = project
            .items
            .iter()
            .flat_map(|i| &i.filaments)
            .chain(project.plates.iter().flat_map(|p| &p.filaments))
            .copied()
            .collect();
        let filament = Some(c.num("wipe_tower_filament", 0.0) as u32).filter(|f| *f > 0);
        used.extend(filament);
        used.sort_unstable();
        used.dedup();

        let layer = project
            .layer_height
            .unwrap_or(f64::INFINITY)
            .min(c.num("layer_height", 0.2));
        let rules = Rules::read(&c, layer, &used);
        let tallest = bed.height.min(1000.0);
        let steps = (tallest / STEP).ceil() as usize;
        let (lo, hi) = bed.bounds();
        let size = bed.size();
        Self {
            sizes: (1..=used.len())
                .map(|n| {
                    (0..=steps)
                        .map(|k| {
                            rules
                                .size(n, k as f64 * STEP)
                                .map(|v| (v * 1000.0).ceil() / 1000.0)
                        })
                        .collect()
                })
                .collect(),
            step: STEP,
            angle: c.num("wipe_tower_rotation_angle", 0.0),
            alone: c.text("print_sequence") == "by object" && !rules.always,
            filament,
            // Orca takes the bed to start at 0, 0 when it checks the tower's place.
            area: (
                [0, 1].map(|k| lo[k].max(0.0) + MARGIN),
                [0, 1].map(|k| hi[k].min(size[k]) - MARGIN),
            ),
        }
    }

    /// The tower for these objects, seen from its corner; `None` when there is none.
    pub fn for_items(&self, project: &Project, plate: &Plate, placed: &[Placed]) -> Option<Standing> {
        if self.sizes.is_empty() || placed.is_empty() || (self.alone && placed.len() > 1) {
            return None;
        }
        let mut used: Vec<u32> = placed
            .iter()
            .flat_map(|p| &project.items[p.item].filaments)
            .chain(&plate.filaments)
            .copied()
            .collect();
        used.sort_unstable();
        used.dedup();
        if used.len() > 1 {
            used.extend(self.filament.filter(|f| !used.contains(f)));
        }
        let height = placed
            .iter()
            .map(|p| {
                let item = &project.items[p.item];
                Footprint::new(item, &project.meshes[item.mesh], p.rot).height
            })
            .fold(0.0, f64::max);
        let row = self.sizes.get(used.len().checked_sub(1)?)?;
        let at = ((height / self.step - 1e-6).ceil() as usize).min(row.len() - 1);
        let [w, d, brim] = row[at];
        (w > 0.0).then(|| Standing::new([w, d], brim, self.angle))
    }

    /// Whether it's fully on the bed at `at`, where Orca leaves it.
    fn holds(&self, s: &Standing, at: P2, bed: &Bed) -> bool {
        let (lo, hi) = self.area;
        (0..2).all(|k| at[k] - s.brim >= lo[k] - 0.02 && at[k] + s.size[k] + s.brim <= hi[k] + 0.02)
            && bed.holds(&s.outline, at)
    }

    /// The free place nearest `want`, which is taken as it is if the tower can stand there.
    fn place(&self, s: &Standing, want: P2, bed: &Bed, objects: &[Vec<P2>]) -> Option<P2> {
        let mut range = [(0.0, 0.0); 2];
        let mut near = want;
        for k in 0..2 {
            let (a, b) = (self.area.0[k] + s.brim, self.area.1[k] - s.brim - s.size[k]);
            if b < a - 0.02 {
                return None;
            }
            let inset = GAP.min((b - a).max(0.0) / 2.0);
            range[k] = (a + inset, b.max(a) - inset);
            if !(a..=b.max(a)).contains(&want[k]) {
                near[k] = want[k].clamp(range[k].0, range[k].1);
            }
        }
        let clear = |hull: &[P2], at: P2| {
            let here: Vec<P2> = hull.iter().map(|p| [p[0] + at[0], p[1] + at[1]]).collect();
            !objects.iter().any(|o| touches(o, &here))
        };
        if self.holds(s, near, bed) && clear(&s.outline.hull, near) {
            return Some(near);
        }
        let wide = Standing::new(s.size, s.brim + GAP, self.angle).outline.hull;
        let step = (bed.size()[0].max(bed.size()[1]) / 150.0).max(1.0);
        let mut spots: Vec<P2> = Vec::new();
        let along = |k: usize| {
            let (a, b) = range[k];
            let n = ((b - a) / step).floor().max(0.0) as usize;
            // Both ends too: the corners are often what's left.
            (0..=n).map(move |i| a + i as f64 * step).chain([b])
        };
        for x in along(0) {
            spots.extend(along(1).map(|y| [x, y]));
        }
        let off = |p: &P2| (p[0] - near[0]).powi(2) + (p[1] - near[1]).powi(2);
        spots.sort_by(|a, b| off(a).total_cmp(&off(b)));
        spots
            .into_iter()
            .find(|p| self.holds(s, *p, bed) && clear(&wide, *p))
    }

    /// Where the project has plate `index`'s tower, on our bed.
    fn wanted(project: &Project, index: usize, bed: &Bed) -> P2 {
        let mut at = [0, 1].map(|k| {
            let key = ["wipe_tower_x", "wipe_tower_y"][k];
            let all = match project.config.get(key) {
                Some(Value::Array(a)) => a.iter().filter_map(number).collect(),
                Some(v) => number(v).into_iter().collect(),
                None => Vec::new(),
            };
            all.get(index).or(all.first()).copied().unwrap_or(DEFAULT_AT[k])
        });
        if let Some(old) = &project.bed {
            let (from, to) = (old.center(), bed.center());
            at = [0, 1].map(|k| at[k] - from[k] + to[k]);
        }
        at
    }

    /// [`fit`], with room for the tower. Also says where that goes, if there is one and it fits.
    pub fn fit(&self, project: &Project, index: usize, bed: &Bed, rearrange: bool) -> (Fit, Option<P2>) {
        let plate = &project.plates[index];
        let first = fit(project, index, bed, rearrange);
        let Some(s) = self.for_items(project, plate, &first.items) else {
            return (first, None);
        };
        let want = Self::wanted(project, index, bed);
        if let Some(at) = self.place(&s, want, bed, &hulls(project, &first.items)) {
            return (first, Some(at));
        }
        // The objects are in its way: they go around it. Try it where it was, then in the corners.
        let (lo, hi) = self.area;
        let mut best: Option<(Fit, P2)> = None;
        for corner in [want, lo, hi, [lo[0], hi[1]], [hi[0], lo[1]]] {
            let Some(at) = self.place(&s, corner, bed, &[]) else {
                break;
            };
            let next = arranged(project, index, bed, Some(s.bounds(at)));
            if best
                .as_ref()
                .is_none_or(|(b, _)| next.dropped.len() < b.dropped.len())
            {
                best = Some((next, at));
            }
            if best.as_ref().is_some_and(|(b, _)| b.dropped.is_empty()) {
                break;
            }
        }
        match best {
            Some((f, at)) => (f, Some(at)),
            None => (first, None),
        }
    }

    /// Where the tower of a layout goes: `at` if that was chosen, else a free place.
    pub fn check(
        &self,
        project: &Project,
        index: usize,
        placed: &[Placed],
        bed: &Bed,
        at: Option<P2>,
    ) -> Result<Option<P2>, String> {
        let Some(s) = self.for_items(project, &project.plates[index], placed) else {
            return Ok(None);
        };
        let objects = hulls(project, placed);
        let Some(at) = at else {
            let want = Self::wanted(project, index, bed);
            return self.place(&s, want, bed, &objects).map(Some).ok_or_else(|| {
                let [w, d] = [0, 1].map(|k| s.size[k] + 2.0 * s.brim);
                format!(
                    "there's no room for the prime tower ({w:.0} × {d:.0} mm), which these filaments need. \
                         Lay it out on the plate, or take something off"
                )
            });
        };
        if !self.holds(&s, at, bed) {
            return Err("the prime tower isn't fully on the build plate".into());
        }
        let here = s.hull_at(at);
        match objects.iter().position(|o| touches(o, &here)) {
            Some(i) => Err(format!(
                "the prime tower overlaps {}",
                project.items[placed[i].item].name
            )),
            None => Ok(Some(at)),
        }
    }
}

fn hulls(project: &Project, placed: &[Placed]) -> Vec<Vec<P2>> {
    placed
        .iter()
        .map(|p| {
            let item = &project.items[p.item];
            let f = Footprint::new(item, &project.meshes[item.mesh], p.rot);
            f.hull.iter().map(|q| [q[0] + p.x, q[1] + p.y]).collect()
        })
        .collect()
}

/// A tower of a certain size.
#[derive(Debug, Clone)]
pub struct Standing {
    pub size: P2,
    pub brim: f64,
    /// With its brim, turned, seen from its corner.
    outline: Footprint,
}

impl Standing {
    fn new(size: P2, brim: f64, angle: f64) -> Self {
        let (sin, cos) = angle.to_radians().sin_cos();
        let ([x0, y0], [x1, y1]) = ([-brim; 2], [size[0] + brim, size[1] + brim]);
        Self {
            size,
            brim,
            outline: Footprint {
                hull: [[x0, y0], [x1, y0], [x1, y1], [x0, y1]]
                    .map(|[x, y]| [x * cos - y * sin, x * sin + y * cos])
                    .to_vec(),
                height: 0.0,
                bottom: 0.0,
            },
        }
    }

    fn hull_at(&self, at: P2) -> Vec<P2> {
        let h = &self.outline.hull;
        h.iter().map(|p| [p[0] + at[0], p[1] + at[1]]).collect()
    }

    fn bounds(&self, at: P2) -> (P2, P2) {
        let h = self.hull_at(at);
        let ends = |k: usize| {
            let v = h.iter().map(move |p| p[k]);
            (v.clone().fold(f64::MAX, f64::min), v.fold(f64::MIN, f64::max))
        };
        let ((x0, x1), (y0, y1)) = (ends(0), ends(1));
        ([x0, y0], [x1, y1])
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::layout::NO_TURN;
    use serde_json::json;
    use std::path::{Path, PathBuf};

    fn fixture(name: &str) -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures")
            .join(name)
    }

    fn square(size: f64) -> Bed {
        Bed {
            shape: vec![[0.0, 0.0], [size, 0.0], [size, size], [0.0, size]],
            exclude: Vec::new(),
            height: 250.0,
        }
    }

    /// Three plates and four filaments: a and b (2 filaments), c, d (painted with a second one).
    fn project(more: Value) -> Project {
        let mut p = Project::read(&fixture("plates.3mf")).unwrap();
        let full = json!({
            "enable_prime_tower": "1", "prime_tower_width": "60", "prime_volume": "45",
            "prime_tower_brim_width": "3", "wipe_tower_wall_type": "rib", "wipe_tower_rib_width": "8",
            "prime_tower_infill_gap": "150%", "wipe_tower_extra_spacing": "100%",
            "initial_layer_print_height": "0.2", "layer_height": "0.2", "flush_multiplier": ["0.3"],
            "filament_prime_volume": ["45", "45", "45", "45"],
            "flush_volumes_matrix": (0..16).map(|i| if i % 5 == 0 { "0" } else { "280" }).collect::<Vec<_>>(),
        });
        for from in [full, more] {
            p.config.extend(from.as_object().unwrap().clone());
        }
        p
    }

    fn tower(p: &Project, machine: Value, bed: &Bed) -> Tower {
        let library = Library::load(&fixture("profiles")).unwrap();
        let mut m = json!({"printer_model": "Voron 2.4 350", "nozzle_diameter": ["0.4"]});
        let m = m.as_object_mut().unwrap();
        m.extend(machine.as_object().unwrap().clone());
        Tower::new(p, m, bed, &library)
    }

    #[test]
    fn as_big_as_orca_makes_it() {
        // The first layer as OrcaSlicer 2.5.1 printed it, brim included, for 20 mm tall objects.
        let bed = square(350.0);
        let semm = json!({});
        let own = json!({"single_extruder_multi_material": "0"});
        let qidi = json!({"wipe_tower_type": "type1"});
        let rect = json!({"wipe_tower_wall_type": "rectangle"});
        for (machine, more, n, [w, d]) in [
            (&semm, json!({}), 2, [34.0, 33.9]),
            (&semm, json!({}), 3, [44.0, 44.7]),
            (&semm, json!({}), 4, [52.0, 52.0]),
            (&semm, rect.clone(), 2, [66.4, 15.8]),
            (&semm, rect.clone(), 3, [66.4, 25.7]),
            (&semm, json!({"layer_height": "0.12"}), 2, [40.5, 40.6]),
            (&own, json!({}), 2, [24.6, 24.6]),
            (&own, json!({}), 4, [37.5, 38.0]),
            (&own, rect.clone(), 3, [66.4, 14.9]),
            (&qidi, rect, 3, [66.8, 20.4]),
        ] {
            let p = project(more.clone());
            let t = tower(&p, machine.clone(), &bed);
            // The fixture uses three filaments; the size only depends on how many.
            let mut p4 = p.clone();
            p4.items[0].filaments.extend([2, 3, 4]);
            let t = if n > t.sizes.len() {
                tower(&p4, machine.clone(), &bed)
            } else {
                t
            };
            let [tw, td, brim] = t.sizes[n - 1][4];
            for (is, was) in [(tw + 2.0 * brim, w), (td + 2.0 * brim, d)] {
                assert!(
                    (-1.0..5.0).contains(&(is - was)),
                    "{machine} {more} {n}: {is:.1}, Orca {was}"
                );
            }
        }
    }

    #[test]
    fn only_where_orca_prints_one() {
        let bed = square(350.0);
        let p = project(json!({}));
        assert_eq!(p.items[1].filaments, [2]);
        assert_eq!(p.items[3].filaments, [1, 2], "painted");
        let t = tower(&p, json!({}), &bed);
        let on = |t: &Tower, i: usize| t.fit(&p, i, &bed, false).1.is_some();
        assert!(on(&t, 0) && !on(&t, 1) && on(&t, 2), "plate 2 has one filament");
        for (key, v) in [
            ("enable_prime_tower", "0"),
            ("belt_printer", "1"),
            ("spiral_mode", "1"),
        ] {
            let t = tower(&project(json!({key: v})), json!({}), &bed);
            assert!(t.sizes.is_empty(), "{key}");
        }
        // One object after the other: only with a single one.
        let t = tower(&project(json!({"print_sequence": "by object"})), json!({}), &bed);
        assert!(!on(&t, 0) && on(&t, 2));
        let t = tower(&project(json!({"timelapse_type": "1"})), json!({}), &bed);
        assert!(on(&t, 1), "a smooth timelapse needs one anyway");
    }

    #[test]
    fn it_stands_clear() {
        let p = project(json!({}));
        for size in [350.0, 180.0, 120.0] {
            let bed = square(size);
            let t = tower(&p, json!({}), &bed);
            let (fit, at) = t.fit(&p, 0, &bed, false);
            assert!(fit.dropped.is_empty(), "{size}");
            let at = at.unwrap();
            assert_eq!(t.check(&p, 0, &fit.items, &bed, Some(at)), Ok(Some(at)), "{size}");
            assert!(t.check(&p, 0, &fit.items, &bed, None).unwrap().is_some());
        }
        // Kept where the project has it, relative to the middle.
        let bed = square(350.0);
        let t = tower(&p, json!({}), &bed);
        assert_eq!(t.fit(&p, 0, &bed, false).1, Some([15.0 + 47.0, 220.0 + 47.0]));

        let one = |item, x, y| Placed {
            item,
            x,
            y,
            rot: NO_TURN,
        };
        let on = [one(0, 100.0, 100.0), one(1, 250.0, 250.0)];
        let bad = t.check(&p, 0, &on, &bed, Some([90.0, 90.0])).unwrap_err();
        assert_eq!(bad, "the prime tower overlaps bracket");
        let bad = t.check(&p, 0, &on, &bed, Some([330.0, 90.0])).unwrap_err();
        assert_eq!(bad, "the prime tower isn't fully on the build plate");
        // No room at all.
        let small = square(40.0);
        let t = tower(&p, json!({}), &small);
        let bad = t.check(&p, 0, &[one(0, 20.0, 20.0), one(1, 20.0, 20.0)], &small, None);
        assert!(bad.unwrap_err().contains("no room for the prime tower"));
    }
}
