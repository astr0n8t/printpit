//! What the plate editor shows: the bed, the project's plates and objects, each plate fitted to the
//! bed, and the meshes thinned out for display.
//!
//! On the wire (`POST /v1/scene`): a little-endian `u32`, that many bytes of JSON (padded with
//! spaces to a multiple of 4), then for each mesh its points (`f32` ×3) and triangles (`u32` ×3).
//! printpit passes it on to the browser as it is.

use std::collections::HashMap;

use serde_json::json;

use crate::layout::{Bed, fit};
use crate::library::{Library, Profile};
use crate::project::{Mesh, Project};
use crate::tower::Tower;

/// Triangles across all meshes: smooth on a phone, a few MB.
const MAX_SHOWN: usize = 240_000;
/// Every mesh keeps about this many however many there are.
const MIN_PER_MESH: usize = 400;

/// The scene for `project` on `machine`'s bed.
pub fn encode(project: &Project, bed: &Bed, machine: &Profile, library: &Library) -> Vec<u8> {
    let tower = Tower::new(project, machine, bed, library);
    let total: usize = project.meshes.iter().map(|m| m.triangles.len()).sum();
    let shown: Vec<Mesh> = project
        .meshes
        .iter()
        .map(|m| {
            let share = (m.triangles.len() as f64 * MAX_SHOWN as f64 / total.max(1) as f64) as usize;
            thin(m, share.max(MIN_PER_MESH))
        })
        .collect();
    let head = json!({
        "bed": bed,
        "source": {
            "printer": project.printer,
            "size": project.bed.as_ref().map(Bed::size),
        },
        "meshes": project.meshes.iter().zip(&shown).map(|(full, m)| json!({
            "points": m.vertices.len(),
            "triangles": m.triangles.len(),
            // Of the full mesh: positions are relative to its middle.
            "center": full.center(),
        })).collect::<Vec<_>>(),
        "items": project.items.iter().map(|i| json!({
            "name": i.name,
            "mesh": i.mesh,
            "linear": i.linear,
            "printable": i.printable,
            "filaments": i.filaments,
        })).collect::<Vec<_>>(),
        // Only for a job that keeps the project's filaments.
        "tower": tower,
        "plates": project.plates.iter().enumerate().map(|(k, p)| {
            let (around, at) = tower.fit(project, k, bed, false);
            json!({
                "id": p.id,
                "name": p.name,
                "items": p.items,
                "filaments": p.filaments,
                "fit": fit(project, k, bed, false),
                "towered": at.map(|at| json!({ "fit": around, "at": at })),
            })
        }).collect::<Vec<_>>(),
    });
    let mut text = head.to_string().into_bytes();
    text.resize(text.len().next_multiple_of(4), b' ');
    let mut out = (text.len() as u32).to_le_bytes().to_vec();
    out.extend(text);
    for m in &shown {
        out.extend(m.vertices.iter().flatten().flat_map(|v| v.to_le_bytes()));
        out.extend(m.triangles.iter().flatten().flat_map(|v| v.to_le_bytes()));
    }
    out
}

/// At most about `max` triangles: points in the same cell of a grid become one of them (an original
/// point, so flat faces stay flat), and triangles that collapse go.
fn thin(mesh: &Mesh, max: usize) -> Mesh {
    if mesh.triangles.len() <= max {
        return mesh.clone();
    }
    let (lo, hi) = mesh.bounds();
    let size = (0..3).map(|k| hi[k] - lo[k]).fold(0.0f32, f32::max).max(1e-6);
    // A surface crosses about 6·n² cells, two triangles each; then coarser until it fits.
    let mut cells = ((max as f32 / 2.0).sqrt() * 1.5).max(4.0);
    loop {
        let m = cluster(mesh, lo, size / cells);
        if m.triangles.len() <= max || cells <= 4.0 {
            return m;
        }
        cells *= 0.75;
    }
}

fn cluster(mesh: &Mesh, lo: [f32; 3], cell: f32) -> Mesh {
    let mut out = Mesh::default();
    let mut seen: HashMap<[i32; 3], u32> = HashMap::new();
    let to: Vec<u32> = mesh
        .vertices
        .iter()
        .map(|v| {
            let key = [0, 1, 2].map(|k| ((v[k] - lo[k]) / cell) as i32);
            *seen.entry(key).or_insert_with(|| {
                out.vertices.push(*v);
                out.vertices.len() as u32 - 1
            })
        })
        .collect();
    out.triangles = mesh
        .triangles
        .iter()
        .map(|t| t.map(|v| to[v as usize]))
        .filter(|[a, b, c]| a != b && b != c && a != c)
        .collect();
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A `n`×`n` sheet, 100 mm wide, with a bump.
    fn sheet(n: u32) -> Mesh {
        let mut m = Mesh::default();
        for y in 0..=n {
            for x in 0..=n {
                let (u, v) = (x as f32 / n as f32, y as f32 / n as f32);
                m.vertices.push([u * 100.0, v * 100.0, (u * 9.0).sin() * 5.0]);
            }
        }
        for y in 0..n {
            for x in 0..n {
                let a = y * (n + 1) + x;
                m.triangles.push([a, a + 1, a + n + 2]);
                m.triangles.push([a, a + n + 2, a + n + 1]);
            }
        }
        m
    }

    #[test]
    fn big_meshes_are_thinned() {
        let m = sheet(400);
        let t = thin(&m, 20_000);
        assert!(
            (5_000..=20_000).contains(&t.triangles.len()),
            "{}",
            t.triangles.len()
        );
        let n = t.vertices.len() as u32;
        assert!(t.triangles.iter().flatten().all(|v| *v < n));
        let (a, b) = (m.bounds(), t.bounds());
        for k in 0..2 {
            assert!((a.0[k] - b.0[k]).abs() < 2.0 && (a.1[k] - b.1[k]).abs() < 2.0);
        }
        let small = sheet(10);
        assert_eq!(
            thin(&small, 1000).triangles.len(),
            200,
            "small ones are left alone"
        );
    }
}
