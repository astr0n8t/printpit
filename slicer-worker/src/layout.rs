//! Where objects go on the plate: the printer's bed, each object's footprint on it, and fitting a
//! project's plate onto a bed it wasn't laid out for.
//!
//! Orca's CLI moves a project onto another bed itself, but an object that then hangs over the edge
//! is left out of the print without an error. So the worker decides every position, checks each
//! object lies fully on the bed, and has Orca keep them (`--arrange 0`).

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::library::Profile;
use crate::project::{Item, Mesh, Project};

pub type P2 = [f64; 2];
type P3 = [f64; 3];
type M3 = [[f64; 3]; 3];

/// Objects one slice may place.
pub const MAX_PLACED: usize = 64;
/// Space left between objects when arranging, in mm.
const GAP: f64 = 5.0;
/// How far over the edge still counts as on the bed (float noise from the file's decimals).
const SLACK: f64 = 0.02;

/// The printable area of a machine profile.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Bed {
    pub shape: Vec<P2>,
    /// A part of the bed that can't be printed on (`bed_exclude_area`), when there is one.
    pub exclude: Vec<P2>,
    pub height: f64,
}

/// `["0x0", "220x0", …]`, or the same as one comma-separated string.
fn points(v: Option<&Value>) -> Vec<P2> {
    let one = |s: &str| -> Option<P2> {
        let (x, y) = s.trim().split_once('x')?;
        Some([x.trim().parse().ok()?, y.trim().parse().ok()?])
    };
    let list: Vec<&str> = match v {
        Some(Value::Array(a)) => a
            .iter()
            .filter_map(Value::as_str)
            .flat_map(|s| s.split(','))
            .collect(),
        Some(Value::String(s)) => s.split(',').collect(),
        _ => Vec::new(),
    };
    list.into_iter()
        .filter_map(one)
        .filter(|p| p.iter().all(|c| c.is_finite()))
        .collect()
}

impl Bed {
    pub fn from_profile(p: &Profile) -> Option<Self> {
        let shape = points(p.get("printable_area"));
        let (lo, hi) = bounds(&shape)?;
        if shape.len() < 3 || hi[0] - lo[0] < 1.0 || hi[1] - lo[1] < 1.0 {
            return None;
        }
        let exclude = points(p.get("bed_exclude_area"));
        let height = match p.get("printable_height") {
            Some(Value::Array(a)) => a.first().and_then(number),
            v => v.and_then(number),
        };
        Some(Self {
            shape,
            exclude: if exclude.len() >= 3 { exclude } else { Vec::new() },
            height: height.filter(|h| *h > 0.0).unwrap_or(1e6),
        })
    }

    pub fn bounds(&self) -> (P2, P2) {
        bounds(&self.shape).unwrap_or_default()
    }

    pub fn center(&self) -> P2 {
        let (lo, hi) = self.bounds();
        [(lo[0] + hi[0]) / 2.0, (lo[1] + hi[1]) / 2.0]
    }

    pub fn size(&self) -> P2 {
        let (lo, hi) = self.bounds();
        [hi[0] - lo[0], hi[1] - lo[1]]
    }

    /// Whether a footprint at `at` lies fully on the printable part of the bed.
    pub fn holds(&self, f: &Footprint, at: P2) -> bool {
        if f.height > self.height + SLACK {
            return false;
        }
        let hull: Vec<P2> = f.hull.iter().map(|p| [p[0] + at[0], p[1] + at[1]]).collect();
        hull.iter().all(|p| on_polygon(&self.shape, *p)) && !touches(&self.exclude, &hull)
    }

    /// Where a project puts plate `index` (from 0) of `count` with this bed: plates sit in a grid of
    /// about as many columns as rows, a fifth of a plate apart (Orca's `PartPlateList`).
    pub fn plate_origin(&self, index: usize, count: usize) -> P2 {
        let cols = (count.max(1) as f64).sqrt().ceil() as usize;
        let [w, d] = self.size().map(|v| v.trunc() * 1.2);
        [(index % cols) as f64 * w, -((index / cols) as f64) * d]
    }
}

fn number(v: &Value) -> Option<f64> {
    match v {
        Value::String(s) => s.trim().parse().ok(),
        v => v.as_f64(),
    }
}

fn bounds(pts: &[P2]) -> Option<(P2, P2)> {
    let first = *pts.first()?;
    Some(pts.iter().fold((first, first), |(lo, hi), p| {
        (
            [lo[0].min(p[0]), lo[1].min(p[1])],
            [hi[0].max(p[0]), hi[1].max(p[1])],
        )
    }))
}

/// Even-odd, so it also holds for the odd profiles whose exclusion polygon touches itself.
fn inside(poly: &[P2], p: P2) -> bool {
    let mut odd = false;
    for (i, a) in poly.iter().enumerate() {
        let b = poly[(i + 1) % poly.len()];
        if (a[1] > p[1]) != (b[1] > p[1]) && p[0] < (b[0] - a[0]) * (p[1] - a[1]) / (b[1] - a[1]) + a[0] {
            odd = !odd;
        }
    }
    odd
}

fn distance(a: P2, b: P2, p: P2) -> f64 {
    let (dx, dy) = (b[0] - a[0], b[1] - a[1]);
    let len = dx * dx + dy * dy;
    let t = if len > 0.0 {
        (((p[0] - a[0]) * dx + (p[1] - a[1]) * dy) / len).clamp(0.0, 1.0)
    } else {
        0.0
    };
    (p[0] - a[0] - t * dx).hypot(p[1] - a[1] - t * dy)
}

/// Inside, or on the edge.
fn on_polygon(poly: &[P2], p: P2) -> bool {
    inside(poly, p) || (0..poly.len()).any(|i| distance(poly[i], poly[(i + 1) % poly.len()], p) <= SLACK)
}

fn well_inside(poly: &[P2], p: P2) -> bool {
    inside(poly, p) && (0..poly.len()).all(|i| distance(poly[i], poly[(i + 1) % poly.len()], p) > SLACK)
}

fn middle(pts: &[P2]) -> P2 {
    let n = pts.len() as f64;
    pts.iter()
        .fold([0.0; 2], |a, p| [a[0] + p[0] / n, a[1] + p[1] / n])
}

/// Whether two polygons overlap by more than a shared edge.
pub(crate) fn touches(a: &[P2], b: &[P2]) -> bool {
    if a.is_empty() || b.is_empty() {
        return false;
    }
    let side = |p: P2, q: P2, r: P2| (q[0] - p[0]) * (r[1] - p[1]) - (q[1] - p[1]) * (r[0] - p[0]);
    let edges = |poly: &[P2]| -> Vec<(P2, P2)> {
        (0..poly.len())
            .map(|i| (poly[i], poly[(i + 1) % poly.len()]))
            .collect()
    };
    let eb = edges(b);
    edges(a).into_iter().any(|(p, q)| {
        eb.iter()
            .any(|&(r, s)| side(p, q, r) * side(p, q, s) < -1e-6 && side(r, s, p) * side(r, s, q) < -1e-6)
    }) || b.iter().chain([&middle(b)]).any(|p| well_inside(a, *p))
        || a.iter().any(|p| well_inside(b, *p))
}

/// A turn as a unit quaternion `[w, x, y, z]`, applied to the object as it is in the file.
pub type Quat = [f64; 4];
pub const NO_TURN: Quat = [1.0, 0.0, 0.0, 0.0];

fn matrix(q: Quat) -> M3 {
    let n = q.iter().map(|v| v * v).sum::<f64>().sqrt();
    let [w, x, y, z] = q.map(|v| v / n);
    [
        [
            1.0 - 2.0 * (y * y + z * z),
            2.0 * (x * y - w * z),
            2.0 * (x * z + w * y),
        ],
        [
            2.0 * (x * y + w * z),
            1.0 - 2.0 * (x * x + z * z),
            2.0 * (y * z - w * x),
        ],
        [
            2.0 * (x * z - w * y),
            2.0 * (y * z + w * x),
            1.0 - 2.0 * (x * x + y * y),
        ],
    ]
}

pub fn apply(m: &M3, p: P3) -> P3 {
    [0, 1, 2].map(|r| m[r][0] * p[0] + m[r][1] * p[1] + m[r][2] * p[2])
}

fn product(a: &M3, b: &M3) -> M3 {
    let mut out = [[0.0; 3]; 3];
    for (r, row) in out.iter_mut().enumerate() {
        for (c, v) in row.iter_mut().enumerate() {
            *v = (0..3).map(|k| a[r][k] * b[k][c]).sum();
        }
    }
    out
}

/// One object on the plate. `x`/`y` is where the middle of its box (as it is in the file) goes, in
/// the bed's coordinates; it always stands on the bed.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Placed {
    /// Index into [`Project::items`]. The same one may be placed more than once.
    pub item: usize,
    pub x: f64,
    pub y: f64,
    pub rot: Quat,
}

pub fn validate(placed: &[Placed]) -> Result<(), String> {
    if placed.is_empty() {
        return Err("nothing is on the plate".into());
    }
    if placed.len() > MAX_PLACED {
        return Err(format!("at most {MAX_PLACED} objects fit in one job"));
    }
    for p in placed {
        let norm = p.rot.iter().map(|v| v * v).sum::<f64>();
        if !(p.x.abs() < 1e5 && p.y.abs() < 1e5 && (0.9..1.1).contains(&norm)) {
            return Err("a placed object has no usable position".into());
        }
    }
    Ok(())
}

/// An object's outline on the bed and its height, seen from its pivot (the middle of its box).
#[derive(Debug, Clone)]
pub struct Footprint {
    pub hull: Vec<P2>,
    pub height: f64,
    /// The lowest point, relative to the pivot.
    pub bottom: f64,
}

impl Footprint {
    pub fn new(item: &Item, mesh: &Mesh, rot: Quat) -> Self {
        let m = product(&matrix(rot), &item.linear);
        let c = apply(&m, mesh.center());
        let (mut lo, mut hi) = (f64::INFINITY, f64::NEG_INFINITY);
        let mut pts: Vec<P2> = Vec::with_capacity(mesh.vertices.len());
        for v in &mesh.vertices {
            let p = apply(&m, v.map(f64::from));
            lo = lo.min(p[2] - c[2]);
            hi = hi.max(p[2] - c[2]);
            pts.push([p[0] - c[0], p[1] - c[1]]);
        }
        Self {
            hull: hull(pts),
            height: hi - lo,
            bottom: lo,
        }
    }

    pub fn size(&self) -> P2 {
        let (lo, hi) = bounds(&self.hull).unwrap_or_default();
        [hi[0] - lo[0], hi[1] - lo[1]]
    }
}

/// Convex hull (monotone chain), counter-clockwise.
fn hull(mut pts: Vec<P2>) -> Vec<P2> {
    pts.sort_by(|a, b| a[0].total_cmp(&b[0]).then(a[1].total_cmp(&b[1])));
    pts.dedup();
    if pts.len() < 3 {
        return pts;
    }
    let mut out: Vec<P2> = Vec::new();
    for pass in 0..2 {
        let start = out.len();
        let next: Box<dyn Iterator<Item = &P2>> = if pass == 0 {
            Box::new(pts.iter())
        } else {
            Box::new(pts.iter().rev())
        };
        for p in next {
            while out.len() >= start + 2 {
                let (a, b) = (out[out.len() - 2], out[out.len() - 1]);
                if (b[0] - a[0]) * (p[1] - a[1]) - (b[1] - a[1]) * (p[0] - a[0]) > 0.0 {
                    break;
                }
                out.pop();
            }
            out.push(*p);
        }
        out.pop();
    }
    out
}

/// The transform to write into the 3MF for `p`, as its twelve numbers, with the plate's own origin
/// added.
pub fn transform(project: &Project, p: &Placed, origin: P2) -> [f64; 12] {
    let item = &project.items[p.item];
    let mesh = &project.meshes[item.mesh];
    let foot = Footprint::new(item, mesh, p.rot);
    let m = product(&matrix(p.rot), &item.linear);
    let c = apply(&m, mesh.center());
    [
        m[0][0],
        m[1][0],
        m[2][0],
        m[0][1],
        m[1][1],
        m[2][1],
        m[0][2],
        m[1][2],
        m[2][2],
        origin[0] + p.x - c[0],
        origin[1] + p.y - c[1],
        -foot.bottom - c[2],
    ]
}

/// The first object that isn't fully on the bed, as a message.
pub fn check(project: &Project, placed: &[Placed], bed: &Bed) -> Result<(), String> {
    for p in placed {
        let item = project
            .items
            .get(p.item)
            .ok_or("the layout names an object that isn't in the model")?;
        let f = Footprint::new(item, &project.meshes[item.mesh], p.rot);
        if f.height > bed.height + SLACK {
            return Err(format!(
                "{} is {:.0} mm tall as placed; this printer prints up to {:.0} mm",
                item.name, f.height, bed.height
            ));
        }
        if !bed.holds(&f, [p.x, p.y]) {
            return Err(format!("{} isn't fully on the build plate", item.name));
        }
    }
    Ok(())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum How {
    /// The project's own layout, about the middle of the bed.
    Kept,
    /// The same, moved as a group.
    Centred,
    /// Laid out afresh.
    Arranged,
}

/// A plate fitted to a bed.
#[derive(Debug, Clone, Serialize)]
pub struct Fit {
    pub items: Vec<Placed>,
    /// Objects there was no room for.
    pub dropped: Vec<usize>,
    pub how: How,
}

/// Fits plate `index` onto `bed`: keeps the project's layout if everything still lies on the bed,
/// else lays the objects out again.
pub fn fit(project: &Project, index: usize, bed: &Bed, rearrange: bool) -> Fit {
    let chosen = printed(project, index);
    let feet: Vec<Footprint> = chosen
        .iter()
        .map(|i| {
            let item = &project.items[*i];
            Footprint::new(item, &project.meshes[item.mesh], NO_TURN)
        })
        .collect();
    let at = |pos: Vec<P2>, how: How| Fit {
        items: chosen
            .iter()
            .zip(pos)
            .map(|(i, p)| Placed {
                item: *i,
                x: p[0],
                y: p[1],
                rot: NO_TURN,
            })
            .collect(),
        dropped: Vec::new(),
        how,
    };
    let fits = |pos: &[P2]| feet.iter().zip(pos).all(|(f, p)| bed.holds(f, *p));

    if !rearrange && !chosen.is_empty() {
        // Relative to the project's bed, or to its own grid of plates when that's unknown.
        let origin = project.bed.as_ref().map(|b| {
            let (o, c) = (b.plate_origin(index, project.plates.len()), b.center());
            [o[0] + c[0], o[1] + c[1]]
        });
        let was: Vec<P2> = chosen
            .iter()
            .map(|i| {
                let item = &project.items[*i];
                let c = apply(&item.linear, project.meshes[item.mesh].center());
                [item.offset[0] + c[0], item.offset[1] + c[1]]
            })
            .collect();
        let to = bed.center();
        let moved = |from: P2| -> Vec<P2> {
            was.iter()
                .map(|p| [p[0] - from[0] + to[0], p[1] - from[1] + to[1]])
                .collect()
        };
        if let Some(pos) = origin.map(moved).filter(|p| fits(p)) {
            return at(pos, How::Kept);
        }
        let all: Vec<P2> = feet
            .iter()
            .zip(&was)
            .flat_map(|(f, w)| f.hull.iter().map(|p| [p[0] + w[0], p[1] + w[1]]))
            .collect();
        if let Some((lo, hi)) = bounds(&all) {
            let pos = moved([(lo[0] + hi[0]) / 2.0, (lo[1] + hi[1]) / 2.0]);
            if fits(&pos) {
                return at(pos, How::Centred);
            }
        }
    }

    arranged(project, index, bed, None)
}

/// What plate `index` prints.
fn printed(project: &Project, index: usize) -> Vec<usize> {
    let on = project.plates[index].items.iter().copied();
    on.filter(|i| project.items[*i].printable)
        .take(MAX_PLACED)
        .collect()
}

/// Lays plate `index` out afresh, around a box that's `taken`.
pub(crate) fn arranged(project: &Project, index: usize, bed: &Bed, taken: Option<(P2, P2)>) -> Fit {
    let chosen = printed(project, index);
    let (mut items, mut dropped) = (Vec::new(), Vec::new());
    for (i, spot) in chosen.iter().zip(arrange(project, &chosen, bed, taken)) {
        match spot {
            Some((p, rot)) => items.push(Placed {
                item: *i,
                x: p[0],
                y: p[1],
                rot,
            }),
            None => dropped.push(*i),
        }
    }
    Fit {
        items,
        dropped,
        how: How::Arranged,
    }
}

/// Packs objects by their boxes around the middle of the bed, biggest first, turned a quarter only
/// when they don't fit otherwise. The browser's "arrange" does the same (`static/js/plate.js`).
fn arrange(
    project: &Project,
    items: &[usize],
    bed: &Bed,
    around: Option<(P2, P2)>,
) -> Vec<Option<(P2, Quat)>> {
    const QUARTER: Quat = [
        std::f64::consts::FRAC_1_SQRT_2,
        0.0,
        0.0,
        std::f64::consts::FRAC_1_SQRT_2,
    ];
    let (lo, hi) = bed.bounds();
    let mid = bed.center();
    let step = (bed.size()[0].max(bed.size()[1]) / 150.0).max(1.0);
    let mut spots: Vec<P2> = Vec::new();
    // From the middle outwards, so a lone object lands exactly in the centre.
    let steps = |half: f64| (half / step).floor() as i64;
    let (nx, ny) = (steps(hi[0] - mid[0]), steps(hi[1] - mid[1]));
    for ix in -nx..=nx {
        for iy in -ny..=ny {
            let p = [mid[0] + ix as f64 * step, mid[1] + iy as f64 * step];
            if p[0] > lo[0] && p[1] > lo[1] {
                spots.push(p);
            }
        }
    }
    let off = |p: &P2| (p[0] - mid[0]).powi(2) + (p[1] - mid[1]).powi(2);
    spots.sort_by(|a, b| off(a).total_cmp(&off(b)));

    let turned: Vec<[(Footprint, Quat); 2]> = items
        .iter()
        .map(|i| {
            let item = &project.items[*i];
            [NO_TURN, QUARTER].map(|q| (Footprint::new(item, &project.meshes[item.mesh], q), q))
        })
        .collect();
    let mut order: Vec<usize> = (0..items.len()).collect();
    let area = |i: &usize| {
        let s = turned[*i][0].0.size();
        s[0] * s[1]
    };
    order.sort_by(|a, b| area(b).total_cmp(&area(a)));

    let mut out: Vec<Option<(P2, Quat)>> = vec![None; items.len()];
    let mut taken: Vec<(P2, P2)> = around.into_iter().collect();
    for i in order {
        'turns: for (f, q) in &turned[i] {
            let Some((flo, fhi)) = bounds(&f.hull) else {
                continue;
            };
            for s in &spots {
                let (a, b) = (
                    [s[0] + flo[0] - GAP, s[1] + flo[1] - GAP],
                    [s[0] + fhi[0] + GAP, s[1] + fhi[1] + GAP],
                );
                let clear = taken
                    .iter()
                    .all(|(tlo, thi)| a[0] >= thi[0] || b[0] <= tlo[0] || a[1] >= thi[1] || b[1] <= tlo[1]);
                if clear && bed.holds(f, *s) {
                    taken.push(([a[0] + GAP, a[1] + GAP], [b[0] - GAP, b[1] - GAP]));
                    out[i] = Some((*s, *q));
                    break 'turns;
                }
            }
        }
    }
    if around.is_some() {
        return out;
    }
    // The group in the middle, if it can go there.
    let group: Vec<P2> = taken.iter().flat_map(|(a, b)| [*a, *b]).collect();
    if let Some((glo, ghi)) = bounds(&group) {
        let by = [mid[0] - (glo[0] + ghi[0]) / 2.0, mid[1] - (glo[1] + ghi[1]) / 2.0];
        let moved: Vec<Option<(P2, Quat)>> = out
            .iter()
            .map(|o| o.map(|(p, q)| ([p[0] + by[0], p[1] + by[1]], q)))
            .collect();
        let ok = moved
            .iter()
            .zip(&turned)
            .all(|(o, t)| o.is_none_or(|(p, q)| t.iter().any(|(f, tq)| *tq == q && bed.holds(f, p))));
        if ok {
            return moved;
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::project::Plate;
    use serde_json::json;

    pub fn bed(w: f64, d: f64) -> Bed {
        Bed {
            shape: vec![[0.0, 0.0], [w, 0.0], [w, d], [0.0, d]],
            exclude: Vec::new(),
            height: 200.0,
        }
    }

    fn cuboid(s: P3) -> Mesh {
        let vertices = (0..8)
            .map(|i| [i >> 2 & 1, i >> 1 & 1, i & 1])
            .map(|b: [i32; 3]| [0, 1, 2].map(|k| b[k] as f32 * s[k] as f32))
            .collect();
        Mesh {
            vertices,
            triangles: Vec::new(),
        }
    }

    /// Boxes of `size` with their middle at `at` on the source bed.
    fn project(src: Bed, boxes: &[(P3, P2)]) -> Project {
        Project {
            config: Default::default(),
            layer_height: None,
            bed: Some(src),
            printer: None,
            meshes: boxes.iter().map(|(s, _)| cuboid(*s)).collect(),
            items: boxes
                .iter()
                .enumerate()
                .map(|(i, (s, at))| Item {
                    filaments: vec![1],
                    object: i.to_string(),
                    name: format!("box {i}"),
                    linear: [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]],
                    offset: [at[0] - s[0] / 2.0, at[1] - s[1] / 2.0, 0.0],
                    mesh: i,
                    printable: true,
                })
                .collect(),
            plates: vec![Plate {
                filaments: Vec::new(),
                id: 1,
                name: String::new(),
                items: (0..boxes.len()).collect(),
            }],
        }
    }

    #[test]
    fn beds() {
        let p = |v: Value| v.as_object().unwrap().clone();
        let b = Bed::from_profile(&p(json!({
            "printable_area": ["0x0", "256x0", "256x250", "0x250"],
            "bed_exclude_area": ["0x0", "18x0", "18x28", "0x28"],
            "printable_height": "240"
        })))
        .unwrap();
        assert_eq!(
            (b.size(), b.center(), b.height),
            ([256.0, 250.0], [128.0, 125.0], 240.0)
        );
        assert_eq!(b.exclude.len(), 4);
        let b = Bed::from_profile(&p(
            json!({"printable_area": "0x0,165x0,165x165,0x165", "bed_exclude_area": "0x0"}),
        ))
        .unwrap();
        assert_eq!((b.size()[0], b.exclude.len()), (165.0, 0));
        assert!(Bed::from_profile(&p(json!({"printable_area": ["0x0"]}))).is_none());
        // Orca's grid: 3 plates are 2 columns, 5 are 3.
        let b = bed(256.0, 200.0);
        assert_eq!(b.plate_origin(2, 3), [0.0, -240.0]);
        assert_eq!(b.plate_origin(4, 5), [256.0 * 1.2, -240.0]);
    }

    #[test]
    fn a_layout_that_fits_is_kept() {
        let p = project(
            bed(200.0, 200.0),
            &[([20.0; 3], [50.0, 60.0]), ([20.0; 3], [150.0, 100.0])],
        );
        let f = fit(&p, 0, &bed(200.0, 200.0), false);
        assert_eq!(f.how, How::Kept);
        assert_eq!((f.items[0].x, f.items[0].y), (50.0, 60.0));
        // A bigger bed: the same layout about its middle.
        let f = fit(&p, 0, &bed(300.0, 300.0), false);
        assert_eq!((f.how, f.items[0].x, f.items[1].y), (How::Kept, 100.0, 150.0));
    }

    #[test]
    fn a_layout_from_a_bigger_bed_is_moved_then_rearranged() {
        // In a corner of a 256 bed: off a 120 bed as it is, but fine once centred.
        let p = project(
            bed(256.0, 256.0),
            &[([20.0; 3], [20.0, 20.0]), ([20.0; 3], [50.0, 20.0])],
        );
        let f = fit(&p, 0, &bed(120.0, 120.0), false);
        assert_eq!((f.how, f.items[0].x, f.items[1].x), (How::Centred, 45.0, 75.0));
        // Too spread out: laid out again, apart, on the bed.
        let small = bed(120.0, 120.0);
        let p = project(
            bed(256.0, 256.0),
            &[([20.0; 3], [20.0, 20.0]), ([40.0, 10.0, 5.0], [230.0, 230.0])],
        );
        let f = fit(&p, 0, &small, false);
        assert_eq!((f.how, f.dropped.len(), f.items.len()), (How::Arranged, 0, 2));
        assert_eq!(check(&p, &f.items, &small), Ok(()));
        let (a, b) = (&f.items[0], &f.items[1]);
        assert!(
            (a.x - b.x).abs() >= 35.0 || (a.y - b.y).abs() >= 20.0,
            "{a:?} {b:?}"
        );
    }

    #[test]
    fn what_has_no_room_is_dropped_not_lost() {
        let p = project(
            bed(256.0, 256.0),
            &[
                ([90.0; 3], [60.0, 60.0]),
                ([90.0; 3], [190.0, 190.0]),
                ([10.0; 3], [60.0, 190.0]),
            ],
        );
        let f = fit(&p, 0, &bed(120.0, 120.0), false);
        assert_eq!(f.items.len() + f.dropped.len(), 3);
        assert_eq!(f.dropped, [1]);
        // Only turned a quarter.
        let p = project(bed(256.0, 256.0), &[([150.0, 20.0, 5.0], [128.0, 128.0])]);
        let tall = bed(100.0, 200.0);
        let f = fit(&p, 0, &tall, false);
        assert!(f.items[0].rot[3] > 0.7);
        assert_eq!(check(&p, &f.items, &tall), Ok(()));
    }

    #[test]
    fn the_excluded_corner_and_the_edge() {
        let mut b = bed(100.0, 100.0);
        b.exclude = vec![[0.0, 0.0], [18.0, 0.0], [18.0, 28.0], [0.0, 28.0]];
        let p = project(bed(100.0, 100.0), &[([20.0, 20.0, 10.0], [50.0, 50.0])]);
        let at = |x, y| {
            check(
                &p,
                &[Placed {
                    item: 0,
                    x,
                    y,
                    rot: NO_TURN,
                }],
                &b,
            )
        };
        assert_eq!(at(90.0, 90.0), Ok(()), "against the edge");
        assert!(at(90.1, 90.0).is_err());
        assert!(at(20.0, 20.0).is_err(), "over the excluded corner");
        assert_eq!(at(28.0, 10.0), Ok(()), "beside it");
        // A round bed: a corner over the rim counts.
        let round = Bed {
            shape: (0..72)
                .map(|i| (i as f64 * 5.0).to_radians())
                .map(|a| [50.0 * a.cos(), 50.0 * a.sin()])
                .collect(),
            ..bed(1.0, 1.0)
        };
        let f = Footprint::new(&p.items[0], &p.meshes[0], NO_TURN);
        assert!(round.holds(&f, [35.0, 0.0]) && !round.holds(&f, [35.0, 35.0]));
    }

    #[test]
    fn turns_stand_on_the_bed() {
        let p = project(bed(100.0, 100.0), &[([10.0, 20.0, 40.0], [50.0, 50.0])]);
        // A quarter about X: the 40 mm side lies along Y.
        let h = std::f64::consts::FRAC_1_SQRT_2;
        let placed = Placed {
            item: 0,
            x: 30.0,
            y: 40.0,
            rot: [h, h, 0.0, 0.0],
        };
        let f = Footprint::new(&p.items[0], &p.meshes[0], placed.rot);
        assert!((f.size()[1] - 40.0).abs() < 1e-6 && (f.height - 20.0).abs() < 1e-6);
        let t = transform(&p, &placed, [100.0, 0.0]);
        // Every corner, through the 3MF's row-vector transform.
        let (mut lo, mut hi) = ([f64::MAX; 3], [f64::MIN; 3]);
        for v in &p.meshes[0].vertices {
            for k in 0..3 {
                let c = (0..3).map(|r| f64::from(v[r]) * t[r * 3 + k]).sum::<f64>() + t[9 + k];
                lo[k] = lo[k].min(c);
                hi[k] = hi[k].max(c);
            }
        }
        let near = |a: P3, b: P3| a.iter().zip(b).all(|(a, b)| (a - b).abs() < 1e-6);
        assert!(
            near(lo, [125.0, 20.0, 0.0]) && near(hi, [135.0, 60.0, 20.0]),
            "{lo:?} {hi:?}"
        );
    }

    #[test]
    fn layouts_are_validated() {
        let p = |x: f64, rot| Placed {
            item: 0,
            x,
            y: 0.0,
            rot,
        };
        assert!(validate(&[]).is_err());
        assert!(validate(&[p(1.0, NO_TURN)]).is_ok());
        assert!(validate(&[p(f64::NAN, NO_TURN)]).is_err());
        assert!(validate(&[p(1.0, [0.0; 4])]).is_err());
        assert!(validate(&vec![p(1.0, NO_TURN); MAX_PLACED + 1]).is_err());
    }
}
