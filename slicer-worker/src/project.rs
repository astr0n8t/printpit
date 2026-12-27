//! Reading and rewriting 3MF projects as Orca and Bambu Studio write them.
//!
//! [`Project::read`] gets what a layout needs: plates, objects, their meshes, and the bed the
//! project was made for. [`rewrite`] copies the file with a new layout for one plate. It edits only
//! what it must (build items, the plates' object lists, the project's bed), so painted supports,
//! seams, modifiers, per-object settings, variable layer heights and pauses all survive.
//!
//! Anything else (STL, OBJ, STEP once converted, other programs' 3MFs) goes through Orca's own `--export-3mf` first,
//! so there is one path. The files are untrusted: sizes are capped while unpacking, not from what
//! the zip claims.

use std::collections::btree_map::Entry;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fs::File;
use std::io::{BufRead, BufReader, Read, Write};
use std::path::Path;

use quick_xml::events::{BytesEnd, BytesStart, Event};
use quick_xml::{Reader, Writer, XmlVersion};
use serde_json::{Value, json};
use zip::ZipArchive;
use zip::write::SimpleFileOptions;

use crate::layout::{Bed, P2, Placed, transform};
use crate::library::Profile;

const ROOT_MODEL: &str = "3D/3dmodel.model";
const MODEL_SETTINGS: &str = "Metadata/model_settings.config";
const PROJECT_SETTINGS: &str = "Metadata/project_settings.config";
const LAYER_GCODE: &str = "Metadata/custom_gcode_per_layer.xml";
const LAYER_RANGES: &str = "Metadata/layer_config_ranges.xml";

const MAX_ENTRIES: usize = 20_000;
/// Everything unpacked from one file.
const MAX_UNPACKED: u64 = 2 << 30;
const MAX_CONFIG: u64 = 64 << 20;
const MAX_VERTICES: usize = 20_000_000;
const MAX_TRIANGLES: usize = 20_000_000;
const MAX_ITEMS: usize = 1000;
const MAX_PLATES: usize = 64;
/// Components inside components.
const MAX_DEPTH: usize = 8;

type M3 = [[f64; 3]; 3];

#[derive(Debug, Default, Clone)]
pub struct Mesh {
    pub vertices: Vec<[f32; 3]>,
    pub triangles: Vec<[u32; 3]>,
}

impl Mesh {
    /// The middle of its box.
    pub fn center(&self) -> [f64; 3] {
        let (lo, hi) = self.bounds();
        [0, 1, 2].map(|k| (f64::from(lo[k]) + f64::from(hi[k])) / 2.0)
    }

    pub fn bounds(&self) -> ([f32; 3], [f32; 3]) {
        if self.vertices.is_empty() {
            return Default::default();
        }
        self.vertices
            .iter()
            .fold(([f32::MAX; 3], [f32::MIN; 3]), |(lo, hi), v| {
                (
                    [0, 1, 2].map(|k| lo[k].min(v[k])),
                    [0, 1, 2].map(|k| hi[k].max(v[k])),
                )
            })
    }
}

/// One object standing somewhere in the project (a 3MF build item).
#[derive(Debug, Clone)]
pub struct Item {
    /// The 3MF object id.
    pub object: String,
    pub name: String,
    /// The file's own turn and scale (columns are the images of X, Y and Z).
    pub linear: M3,
    pub offset: [f64; 3],
    /// Index into [`Project::meshes`].
    pub mesh: usize,
    pub printable: bool,
    /// The filaments it's printed with, from 1, in the project's own settings.
    pub filaments: Vec<u32>,
}

#[derive(Debug, Clone)]
pub struct Plate {
    pub id: u32,
    pub name: String,
    /// Indexes into [`Project::items`].
    pub items: Vec<usize>,
    /// Filaments changed to at a certain height.
    pub filaments: Vec<u32>,
}

#[derive(Debug, Clone, Default)]
pub struct Project {
    /// The bed it was laid out for, when it says.
    pub bed: Option<Bed>,
    pub printer: Option<String>,
    pub meshes: Vec<Mesh>,
    pub items: Vec<Item>,
    pub plates: Vec<Plate>,
    /// Its settings (`project_settings.config`).
    pub config: Profile,
    /// The thinnest layers any object asks for itself.
    pub layer_height: Option<f64>,
}

/// What's wrong with the file, for the user.
#[derive(Debug, thiserror::Error)]
#[error("{0}")]
pub struct ProjectError(String);

fn bad(m: impl Into<String>) -> ProjectError {
    ProjectError(m.into())
}

impl From<quick_xml::Error> for ProjectError {
    fn from(e: quick_xml::Error) -> Self {
        bad(format!("the 3MF has broken XML ({e})"))
    }
}

impl From<std::io::Error> for ProjectError {
    fn from(e: std::io::Error) -> Self {
        bad(format!("the 3MF can't be read ({e})"))
    }
}

impl From<zip::result::ZipError> for ProjectError {
    fn from(e: zip::result::ZipError) -> Self {
        bad(format!("the 3MF isn't a readable zip ({e})"))
    }
}

type Result<T> = std::result::Result<T, ProjectError>;
type Zip = ZipArchive<BufReader<File>>;

fn open(path: &Path) -> Result<Zip> {
    let zip = ZipArchive::new(BufReader::new(File::open(path)?))?;
    if zip.len() > MAX_ENTRIES {
        return Err(bad("the 3MF has too many files in it"));
    }
    Ok(zip)
}

/// Fails, rather than truncates, past its limit: half a mesh must not look like a whole one.
struct Capped<R> {
    inner: R,
    left: u64,
}

impl<R: Read> Read for Capped<R> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        let n = self.inner.read(buf)?;
        self.left = self
            .left
            .checked_sub(n as u64)
            .ok_or_else(|| std::io::Error::other("it unpacks to too much"))?;
        Ok(n)
    }
}

fn read_config(zip: &mut Zip, name: &str) -> Result<Option<Vec<u8>>> {
    let Some(i) = zip.index_for_name(name) else {
        return Ok(None);
    };
    let mut buf = Vec::new();
    Capped {
        inner: zip.by_index(i)?,
        left: MAX_CONFIG,
    }
    .read_to_end(&mut buf)?;
    Ok(Some(buf))
}

/// An attribute by its local name (`p:path` and `path` are the same to us).
fn attr(e: &BytesStart<'_>, name: &str) -> Option<String> {
    e.attributes()
        .flatten()
        .find(|a| a.key.local_name().as_ref() == name)
        .and_then(|a| {
            a.normalized_value(XmlVersion::Implicit1_0)
                .ok()
                .map(|v| v.into_owned())
        })
}

fn local<'a>(e: &'a BytesStart<'_>) -> &'a str {
    e.local_name().into_inner()
}

fn parse<T: std::str::FromStr>(e: &BytesStart<'_>, name: &str) -> Result<T> {
    attr(e, name)
        .and_then(|v| v.trim().parse().ok())
        .ok_or_else(|| bad(format!("the 3MF has a <{}> without a usable {name}", local(e))))
}

/// `"m00 m01 … m32"`, or nothing for the identity.
fn matrix(e: &BytesStart<'_>) -> Result<(M3, [f64; 3])> {
    let Some(raw) = attr(e, "transform") else {
        return Ok(([[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]], [0.0; 3]));
    };
    let v: Vec<f64> = raw
        .split_whitespace()
        .filter_map(|n| n.parse().ok())
        .filter(|n: &f64| n.is_finite())
        .collect();
    if v.len() != 12 {
        return Err(bad("the 3MF has a broken transform"));
    }
    Ok((
        [0, 1, 2].map(|r| [v[r], v[3 + r], v[6 + r]]),
        [v[9], v[10], v[11]],
    ))
}

/// An `<object>`: a mesh of its own, or parts from elsewhere.
#[derive(Default)]
struct Object {
    mesh: Mesh,
    /// Filaments painted on it.
    painted: BTreeSet<u32>,
    components: Vec<Component>,
}

struct Component {
    path: String,
    object: String,
    linear: M3,
    offset: [f64; 3],
}

struct BuildItem {
    object: String,
    linear: M3,
    offset: [f64; 3],
    printable: bool,
}

#[derive(Default)]
struct Models {
    /// By file and object id.
    objects: HashMap<(String, String), Object>,
    build: Vec<BuildItem>,
    vertices: usize,
    triangles: usize,
}

impl Models {
    fn read(&mut self, path: &str, xml: impl BufRead) -> Result<()> {
        let mut r = Reader::from_reader(xml);
        let mut buf = Vec::new();
        let mut current: Option<(String, Object)> = None;
        loop {
            let ev = r.read_event_into(&mut buf)?;
            match &ev {
                Event::Eof => break,
                Event::Start(e) | Event::Empty(e) => match (local(e), &mut current) {
                    ("vertex", Some((_, o))) => {
                        let v: [f32; 3] = [parse(e, "x")?, parse(e, "y")?, parse(e, "z")?];
                        self.vertices += 1;
                        if self.vertices > MAX_VERTICES || !v.iter().all(|c| c.is_finite()) {
                            return Err(bad("the model has too many points, or broken ones"));
                        }
                        o.mesh.vertices.push(v);
                    }
                    ("triangle", Some((_, o))) => {
                        self.triangles += 1;
                        if self.triangles > MAX_TRIANGLES {
                            return Err(bad("the model has too many triangles"));
                        }
                        if e.attributes_raw().contains("paint_color")
                            && let Some(p) = attr(e, "paint_color")
                        {
                            painted(&p, &mut o.painted);
                        }
                        o.mesh
                            .triangles
                            .push([parse(e, "v1")?, parse(e, "v2")?, parse(e, "v3")?]);
                    }
                    ("component", Some((_, o))) => {
                        let (linear, offset) = matrix(e)?;
                        o.components.push(Component {
                            path: attr(e, "path")
                                .map_or_else(|| path.to_string(), |p| p.trim_start_matches('/').to_string()),
                            object: parse(e, "objectid")?,
                            linear,
                            offset,
                        });
                    }
                    ("object", _) => current = Some((parse(e, "id")?, Object::default())),
                    // Only the root model's build counts.
                    ("item", _) if path == ROOT_MODEL => {
                        if self.build.len() >= MAX_ITEMS {
                            return Err(bad(format!("the 3MF has more than {MAX_ITEMS} objects")));
                        }
                        let (linear, offset) = matrix(e)?;
                        self.build.push(BuildItem {
                            object: parse(e, "objectid")?,
                            linear,
                            offset,
                            printable: !matches!(attr(e, "printable").as_deref(), Some("0" | "false")),
                        });
                    }
                    _ => {}
                },
                Event::End(e) if e.local_name().into_inner() == "object" => {
                    if let Some((id, o)) = current.take() {
                        let n = o.mesh.vertices.len() as u32;
                        if o.mesh.triangles.iter().flatten().any(|v| *v >= n) {
                            return Err(bad("the model has a triangle with a missing corner"));
                        }
                        self.objects.insert((path.to_string(), id), o);
                    }
                }
                _ => {}
            }
            buf.clear();
        }
        Ok(())
    }

    /// The object's printed parts as one mesh. `parts` says what each part of the object is.
    fn flatten(&self, id: &str, parts: Option<&HashMap<String, String>>) -> Result<Mesh> {
        let mut out = Mesh::default();
        let unit = [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]];
        self.collect(ROOT_MODEL, id, (unit, [0.0; 3]), parts, 0, &mut out)?;
        Ok(out)
    }

    /// Filaments painted on the object's parts.
    fn painted(
        &self,
        path: &str,
        id: &str,
        parts: Option<&HashMap<String, String>>,
        depth: usize,
        out: &mut BTreeSet<u32>,
    ) {
        let Some(o) = self.objects.get(&(path.to_string(), id.to_string())) else {
            return;
        };
        out.extend(&o.painted);
        for c in &o.components {
            let kind = parts.and_then(|p| p.get(&c.object));
            if depth < MAX_DEPTH && kind.is_none_or(|k| k == "normal_part") {
                self.painted(&c.path, &c.object, None, depth + 1, out);
            }
        }
    }

    fn collect(
        &self,
        path: &str,
        id: &str,
        (m, t): (M3, [f64; 3]),
        parts: Option<&HashMap<String, String>>,
        depth: usize,
        out: &mut Mesh,
    ) -> Result<()> {
        if depth > MAX_DEPTH {
            return Err(bad("the 3MF's objects are nested too deeply"));
        }
        let Some(o) = self.objects.get(&(path.to_string(), id.to_string())) else {
            return Ok(());
        };
        let place = |v: [f64; 3]| -> [f64; 3] {
            let r = crate::layout::apply(&m, v);
            [r[0] + t[0], r[1] + t[1], r[2] + t[2]]
        };
        // Components can repeat a mesh, so the total is checked here again.
        if out.vertices.len() + o.mesh.vertices.len() > MAX_VERTICES
            || out.triangles.len() + o.mesh.triangles.len() > MAX_TRIANGLES
        {
            return Err(bad("the model has too many triangles"));
        }
        let base = out.vertices.len() as u32;
        out.vertices.extend(
            o.mesh
                .vertices
                .iter()
                .map(|v| place(v.map(f64::from)).map(|c| c as f32)),
        );
        out.triangles
            .extend(o.mesh.triangles.iter().map(|t| t.map(|v| v + base)));
        for c in &o.components {
            // Modifiers, blockers and negative parts aren't printed themselves.
            let kind = parts.and_then(|p| p.get(&c.object));
            if kind.is_some_and(|k| k != "normal_part") {
                continue;
            }
            let mut linear = [[0.0; 3]; 3];
            for (r, row) in linear.iter_mut().enumerate() {
                for (k, v) in row.iter_mut().enumerate() {
                    *v = (0..3).map(|i| m[r][i] * c.linear[i][k]).sum();
                }
            }
            self.collect(
                &c.path,
                &c.object,
                (linear, place(c.offset)),
                None,
                depth + 1,
                out,
            )?;
        }
        Ok(())
    }
}

/// Adds the filaments in a triangle's `paint_color`: hex digits from the end, each either a split or
/// a painted piece (`TriangleSelector::deserialize`).
fn painted(code: &str, out: &mut BTreeSet<u32>) {
    let mut digits = code.trim().bytes().rev().map(|b| (b as char).to_digit(16));
    while let Some(Some(d)) = digits.next() {
        if d & 3 != 0 {
            continue;
        }
        let filament = match d >> 2 {
            3 => match digits.next().flatten() {
                Some(15) => digits.next().flatten().unwrap_or(0) + 18,
                Some(n) => n + 3,
                None => return,
            },
            n => n,
        };
        if filament > 0 {
            out.insert(filament);
        }
    }
}

/// `Metadata/model_settings.config`: names, part kinds and which object is on which plate.
#[derive(Default)]
struct Settings {
    names: HashMap<String, String>,
    parts: HashMap<String, HashMap<String, String>>,
    /// Each object's own settings.
    options: HashMap<String, HashMap<String, String>>,
    /// Which filament each printed part of an object has (0: the object's).
    part_filaments: HashMap<String, Vec<u32>>,
    plates: Vec<SettingsPlate>,
}

#[derive(Default)]
struct SettingsPlate {
    id: u32,
    name: String,
    /// Object id and which of its instances (from 0).
    instances: Vec<(String, usize)>,
}

impl Settings {
    fn read(xml: &[u8]) -> Result<Self> {
        let mut out = Self::default();
        let mut r = Reader::from_reader(xml);
        let mut buf = Vec::new();
        let mut object: Option<String> = None;
        let mut printed_part = false;
        let mut path: Vec<String> = Vec::new();
        loop {
            let ev = r.read_event_into(&mut buf)?;
            match &ev {
                Event::Eof => break,
                Event::Start(e) | Event::Empty(e) => {
                    let tag = local(e).to_string();
                    match tag.as_str() {
                        "object" => object = attr(e, "id"),
                        "part" => {
                            if let (Some(o), Some(id), Some(kind)) =
                                (&object, attr(e, "id"), attr(e, "subtype"))
                            {
                                // A modifier has no surface of its own but can change the filament.
                                printed_part = matches!(kind.as_str(), "normal_part" | "modifier_part");
                                if printed_part {
                                    out.part_filaments.entry(o.clone()).or_default().push(0);
                                }
                                out.parts.entry(o.clone()).or_default().insert(id, kind);
                            }
                        }
                        "plate" => {
                            if out.plates.len() >= MAX_PLATES {
                                return Err(bad(format!("the 3MF has more than {MAX_PLATES} plates")));
                            }
                            out.plates.push(SettingsPlate::default());
                        }
                        "model_instance" => {
                            if let Some(p) = out.plates.last_mut() {
                                p.instances.push((String::new(), 0));
                            }
                        }
                        "metadata" => {
                            let (Some(k), Some(v)) = (attr(e, "key"), attr(e, "value")) else {
                                buf.clear();
                                continue;
                            };
                            match (path.last().map(String::as_str), k.as_str()) {
                                (Some("object"), "name") => {
                                    if let Some(o) = &object {
                                        out.names.insert(o.clone(), v);
                                    }
                                }
                                (Some("object"), _) => {
                                    if let Some(o) = &object {
                                        out.options.entry(o.clone()).or_default().insert(k, v);
                                    }
                                }
                                (Some("part"), "extruder") if printed_part => {
                                    let part = object
                                        .as_ref()
                                        .and_then(|o| out.part_filaments.get_mut(o)?.last_mut());
                                    if let Some(p) = part {
                                        *p = v.trim().parse().unwrap_or(0);
                                    }
                                }
                                (Some("plate"), "plater_id") => {
                                    if let Some(p) = out.plates.last_mut() {
                                        p.id = v.trim().parse().unwrap_or(0);
                                    }
                                }
                                (Some("plate"), "plater_name") => {
                                    if let Some(p) = out.plates.last_mut() {
                                        p.name = v;
                                    }
                                }
                                (Some("model_instance"), k) => {
                                    if let Some(i) =
                                        out.plates.last_mut().and_then(|p| p.instances.last_mut())
                                    {
                                        match k {
                                            "object_id" => i.0 = v,
                                            "instance_id" => i.1 = v.trim().parse().unwrap_or(0),
                                            _ => {}
                                        }
                                    }
                                }
                                _ => {}
                            }
                        }
                        _ => {}
                    }
                    if matches!(ev, Event::Start(_)) {
                        path.push(tag);
                    }
                }
                Event::End(_) => {
                    path.pop();
                }
                _ => {}
            }
            buf.clear();
        }
        Ok(out)
    }
}

/// Filament changes that aren't in the objects' own settings.
#[derive(Default)]
struct Changes {
    /// At a certain height, by plate number.
    by_plate: HashMap<u32, Vec<u32>>,
    /// For a range of heights of some object. Which one isn't looked up: every object is taken to
    /// have them, which at worst keeps room for a tower that isn't needed.
    ranges: BTreeSet<u32>,
}

fn tool_changes(xml: &[u8]) -> Result<HashMap<u32, Vec<u32>>> {
    let mut out: HashMap<u32, Vec<u32>> = HashMap::new();
    let mut plate = 1;
    let (mut r, mut buf) = (Reader::from_reader(xml), Vec::new());
    loop {
        match r.read_event_into(&mut buf)? {
            Event::Eof => return Ok(out),
            Event::Start(e) | Event::Empty(e) => match local(&e) {
                "plate_info" => plate = parse(&e, "id").unwrap_or(1),
                "layer" if attr(&e, "gcode").as_deref() == Some("tool_change") => {
                    out.entry(plate)
                        .or_default()
                        .extend(parse::<u32>(&e, "extruder").ok());
                }
                _ => {}
            },
            _ => {}
        }
        buf.clear();
    }
}

fn range_filaments(xml: &[u8]) -> Result<BTreeSet<u32>> {
    let mut out = BTreeSet::new();
    let mut inside = false;
    let (mut r, mut buf) = (Reader::from_reader(xml), Vec::new());
    loop {
        match r.read_event_into(&mut buf)? {
            Event::Eof => return Ok(out),
            Event::Start(e) => {
                inside = local(&e) == "option" && attr(&e, "opt_key").as_deref() == Some("extruder");
            }
            Event::Text(t) if inside => out.extend(t.trim().parse::<u32>().ok().filter(|n| *n > 0)),
            Event::End(_) => inside = false,
            _ => {}
        }
        buf.clear();
    }
}

impl Settings {
    /// The filaments an object is printed with (`PartPlate::get_extruders_under_cli`).
    fn filaments(&self, models: &Models, object: &str, config: &Profile, changes: &Changes) -> Vec<u32> {
        let own = self.options.get(object);
        let global = |key: &str| match config.get(key) {
            Some(Value::Array(a)) => a.first().and_then(Value::as_str),
            v => v.and_then(Value::as_str),
        };
        let num = |v: Option<&str>| v.and_then(|v| v.trim().parse::<u32>().ok()).unwrap_or(0);
        let ours = |key: &str| num(own.and_then(|o| o.get(key)).map(String::as_str));
        // An object's own choice, else the project's.
        let either = |key: &str| Some(ours(key)).filter(|v| *v > 0).unwrap_or(num(global(key)));

        let main = ours("extruder").max(1);
        let mut out = changes.ranges.clone();
        models.painted(ROOT_MODEL, object, self.parts.get(object), 0, &mut out);
        match self.part_filaments.get(object) {
            Some(parts) if !parts.is_empty() => {
                out.extend(parts.iter().map(|p| if *p > 0 { *p } else { main }));
            }
            _ => {
                out.insert(main);
            }
        }
        for key in [
            "outer_wall_filament_id",
            "inner_wall_filament_id",
            "sparse_infill_filament_id",
            "internal_solid_filament_id",
            "top_surface_filament_id",
            "bottom_surface_filament_id",
        ] {
            out.insert(either(key));
        }
        let asked = own.is_some_and(|o| o.contains_key("enable_support") || o.contains_key("raft_layers"));
        let support = if asked {
            ours("enable_support") + ours("raft_layers")
        } else {
            num(global("enable_support")) + num(global("raft_layers"))
        };
        if support > 0 {
            out.insert(either("support_filament"));
            out.insert(either("support_interface_filament"));
        }
        out.remove(&0);
        // What the project has no filament for isn't used.
        let known = match config.get("filament_colour") {
            Some(Value::Array(a)) => a.len() as u32,
            _ => 1,
        };
        out.into_iter().filter(|f| *f <= known.max(1)).collect()
    }
}

/// Whether Orca treats the file as a project with plates (it goes by who wrote it), rather than as
/// loose models.
pub fn is_project(path: &Path) -> bool {
    let read = || -> Result<bool> {
        let mut zip = open(path)?;
        let i = zip.index_for_name(ROOT_MODEL).ok_or_else(|| bad("no model"))?;
        let mut head = Vec::new();
        zip.by_index(i)?.take(64 * 1024).read_to_end(&mut head)?;
        let head = String::from_utf8_lossy(&head);
        let by = |tool: &str| {
            head.split("name=\"Application\"")
                .nth(1)
                .and_then(|rest| rest.split_once('>'))
                .is_some_and(|(_, v)| v.trim_start().starts_with(tool))
        };
        Ok((by("BambuStudio-") || by("OrcaSlicer-")) && zip.index_for_name(MODEL_SETTINGS).is_some())
    };
    read().unwrap_or(false)
}

fn short(name: &str, fallback: String) -> String {
    let clean: String = name.chars().filter(|c| !c.is_control()).take(80).collect();
    if clean.trim().is_empty() {
        fallback
    } else {
        clean.trim().to_string()
    }
}

impl Project {
    pub fn read(path: &Path) -> Result<Self> {
        let mut zip = open(path)?;
        let settings = match read_config(&mut zip, MODEL_SETTINGS)? {
            Some(raw) => Settings::read(&raw)?,
            None => Settings::default(),
        };
        let config: Profile = read_config(&mut zip, PROJECT_SETTINGS)?
            .and_then(|raw| serde_json::from_slice(&raw).ok())
            .unwrap_or_default();

        let changes = Changes {
            by_plate: match read_config(&mut zip, LAYER_GCODE)? {
                Some(raw) => tool_changes(&raw)?,
                None => HashMap::new(),
            },
            ranges: match read_config(&mut zip, LAYER_RANGES)? {
                Some(raw) => range_filaments(&raw)?,
                None => BTreeSet::new(),
            },
        };

        let mut models = Models::default();
        let mut left = MAX_UNPACKED;
        for i in 0..zip.len() {
            let f = zip.by_index(i)?;
            let name = f.name()?.trim_start_matches('/').to_string();
            if !name.ends_with(".model") {
                continue;
            }
            let mut xml = BufReader::with_capacity(1 << 16, Capped { inner: f, left });
            models.read(&name, &mut xml)?;
            left = xml.into_inner().left;
        }
        Self::build(models, settings, config, &changes)
    }

    fn build(models: Models, settings: Settings, config: Profile, changes: &Changes) -> Result<Self> {
        let mut meshes: Vec<Mesh> = Vec::new();
        let mut mesh_of: HashMap<&str, usize> = HashMap::new();
        let mut items = Vec::new();
        let mut total = 0usize;
        for (n, b) in models.build.iter().enumerate() {
            let mesh = match mesh_of.get(b.object.as_str()) {
                Some(m) => *m,
                None => {
                    let m = models.flatten(&b.object, settings.parts.get(&b.object))?;
                    total += m.triangles.len();
                    if total > MAX_TRIANGLES {
                        return Err(bad("the model has too many triangles"));
                    }
                    meshes.push(m);
                    mesh_of.insert(&b.object, meshes.len() - 1);
                    meshes.len() - 1
                }
            };
            let filaments = settings.filaments(&models, &b.object, &config, changes);
            items.push(Item {
                filaments,
                object: b.object.clone(),
                name: short(
                    settings.names.get(&b.object).map_or("", String::as_str),
                    format!("object {}", n + 1),
                ),
                linear: b.linear,
                offset: b.offset,
                // Something with no printed part can't be placed or sliced.
                printable: b.printable && !meshes[mesh].triangles.is_empty(),
                mesh,
            });
        }
        if !items.iter().any(|i| !meshes[i.mesh].triangles.is_empty()) {
            return Err(bad(
                "there's no object in this file (a sliced .gcode.3mf holds only G-code)",
            ));
        }
        // An instance is the n-th build item of its object.
        let nth = |object: &str, n: usize| {
            items
                .iter()
                .enumerate()
                .filter(|(_, i)| i.object == object)
                .nth(n)
                .map(|(k, _)| k)
        };
        let mut plates: Vec<Plate> = settings
            .plates
            .iter()
            .enumerate()
            .map(|(k, p)| {
                let mut on: Vec<usize> = p.instances.iter().filter_map(|(o, n)| nth(o, *n)).collect();
                on.sort_unstable();
                on.dedup();
                let id = if p.id > 0 { p.id } else { k as u32 + 1 };
                Plate {
                    id,
                    filaments: changes.by_plate.get(&id).cloned().unwrap_or_default(),
                    name: p.name.chars().filter(|c| !c.is_control()).take(80).collect(),
                    items: on,
                }
            })
            .collect();
        if plates.is_empty() {
            plates.push(Plate {
                id: 1,
                name: String::new(),
                items: (0..items.len()).collect(),
                filaments: changes.by_plate.get(&1).cloned().unwrap_or_default(),
            });
        }
        plates.sort_by_key(|p| p.id);
        if plates.iter().enumerate().any(|(k, p)| p.id != k as u32 + 1) {
            return Err(bad("the 3MF's plates aren't numbered 1, 2, 3, …"));
        }
        Ok(Self {
            bed: Bed::from_profile(&config),
            printer: config
                .get("printer_settings_id")
                .and_then(Value::as_str)
                .map(|s| short(s, String::new()))
                .filter(|s| !s.is_empty()),
            meshes,
            items,
            plates,
            layer_height: settings
                .options
                .values()
                .filter_map(|o| o.get("layer_height")?.trim().parse::<f64>().ok())
                .filter(|h| *h > 0.0)
                .reduce(f64::min),
            config,
        })
    }
}

/// What [`rewrite`] puts in the file.
pub struct NewLayout<'a> {
    pub plate: u32,
    pub placed: &'a [Placed],
    pub bed: &'a Bed,
    /// Its bed keys are copied into the project, so Orca sees nothing to move.
    pub machine: &'a Profile,
    /// Keep the project's process and filaments. Otherwise there is exactly one filament (the
    /// job's), so everything is assigned to it: a printer with one tool must not get a `T1`.
    pub keep_settings: bool,
    /// Where this plate's prime tower goes, if it has one.
    pub tower: Option<P2>,
}

/// Writes `src` to `dest` with one plate laid out anew.
pub fn rewrite(src: &Path, dest: &Path, project: &Project, new: &NewLayout<'_>) -> Result<()> {
    let mut zip = open(src)?;
    let mut out = zip::ZipWriter::new(std::io::BufWriter::new(File::create(dest)?));
    let deflate = SimpleFileOptions::default()
        .compression_method(zip::CompressionMethod::Deflated)
        .compression_level(Some(1))
        .large_file(true);
    let plan = Plan::new(project, new);
    let mut has_config = false;
    let mut left = MAX_UNPACKED;
    for i in 0..zip.len() {
        let name = zip.by_index_raw(i)?.name()?.into_owned();
        let edit: Option<Edit> = match name.trim_start_matches('/') {
            // Written below; sliced leftovers would only confuse.
            PROJECT_SETTINGS => {
                has_config = true;
                continue;
            }
            n if n.ends_with(".gcode") || n.ends_with(".gcode.md5") => continue,
            ROOT_MODEL => Some(Edit::RootModel),
            MODEL_SETTINGS => Some(Edit::ModelSettings),
            LAYER_GCODE if !new.keep_settings => Some(Edit::LayerGcode),
            LAYER_RANGES if !new.keep_settings => Some(Edit::LayerRanges),
            n if n.ends_with(".model") && !new.keep_settings => Some(Edit::Mesh),
            _ => None,
        };
        let Some(edit) = edit else {
            out.raw_copy_file(zip.by_index_raw(i)?)?;
            continue;
        };
        out.start_file(name, deflate)?;
        let mut xml = BufReader::with_capacity(
            1 << 16,
            Capped {
                inner: zip.by_index(i)?,
                left,
            },
        );
        plan.stream(&mut xml, &mut out, edit)?;
        left = xml.into_inner().left;
    }
    let config: Profile = if has_config && new.keep_settings {
        read_config(&mut zip, PROJECT_SETTINGS)?
            .and_then(|raw| serde_json::from_slice(&raw).ok())
            .unwrap_or_default()
    } else {
        Profile::new()
    };
    out.start_file(PROJECT_SETTINGS, deflate)?;
    let config = project_config(config, project, new);
    out.write_all(&serde_json::to_vec(&config).map_err(|e| bad(e.to_string()))?)?;
    out.finish()?.flush()?;
    Ok(())
}

/// The project's settings with our bed in them. With the bed the same as the machine's, Orca doesn't
/// move anything ("shrink to the new bed").
fn project_config(mut config: Profile, project: &Project, new: &NewLayout<'_>) -> Profile {
    config.entry("name").or_insert_with(|| json!("project_settings"));
    config.entry("from").or_insert_with(|| json!("project"));
    for key in ["printable_area", "printable_height", "bed_exclude_area"] {
        match new.machine.get(key) {
            Some(v) => config.insert(key.into(), v.clone()),
            None => config.remove(key),
        };
    }
    // Only this plate is sliced, so the others' towers may be anywhere.
    if let Some(at) = new.tower {
        for (key, v) in ["wipe_tower_x", "wipe_tower_y"].into_iter().zip(at) {
            let all = vec![json!(format!("{v:.3}")); project.plates.len()];
            config.insert(key.into(), Value::Array(all));
        }
    }
    config
}

/// Keys that say which filament prints something.
fn is_filament_key(k: &str) -> bool {
    k == "extruder" || k.ends_with("_filament") || k.ends_with("_filament_id")
}

/// Which part of the file is being copied.
#[derive(Clone, Copy)]
enum Edit {
    RootModel,
    ModelSettings,
    LayerGcode,
    LayerRanges,
    /// Another model file: only its painted colours matter.
    Mesh,
}

/// Where a stream is.
#[derive(Default)]
struct State {
    /// Build items seen so far.
    items: usize,
    plate: usize,
    in_plate: bool,
    /// Depth inside an element being left out.
    skipping: usize,
    in_filament_option: bool,
}

struct Plan {
    plate: usize,
    /// Assign everything to the one filament on the way.
    one_filament: bool,
    /// The new object and transform for each source item that's placed, by its index.
    first: BTreeMap<usize, (String, String)>,
    /// Further copies: their object and transform.
    extra: Vec<(String, String)>,
    /// Objects to write again under a new id: (source id, new id).
    ///
    /// Orca takes an object's height from its first instance, so a copy that's tipped differently
    /// would be cut off at that height. It becomes an object of its own.
    clones: Vec<(String, String)>,
    /// (object id, instance) of everything on the plate.
    instances: Vec<(String, usize)>,
}

impl Plan {
    fn new(project: &Project, new: &NewLayout<'_>) -> Self {
        let plate = (new.plate as usize).saturating_sub(1);
        let origin = new.bed.plate_origin(plate, project.plates.len());
        let mut count: HashMap<&str, usize> = HashMap::new();
        let mut nth = Vec::new();
        for i in &project.items {
            let n = count.entry(&i.object).or_default();
            nth.push(*n);
            *n += 1;
        }
        let mut plan = Self {
            plate,
            one_filament: !new.keep_settings,
            first: BTreeMap::new(),
            extra: Vec::new(),
            clones: Vec::new(),
            instances: Vec::new(),
        };
        // How each object's first instance ends up standing: the direction in it that points up.
        let mut up: HashMap<&str, [f64; 3]> = HashMap::new();
        for (i, item) in project.items.iter().enumerate() {
            up.entry(&item.object)
                .or_insert_with(|| match new.placed.iter().find(|p| p.item == i) {
                    Some(p) => {
                        let t = transform(project, p, origin);
                        [t[2], t[5], t[8]]
                    }
                    None => item.linear[2],
                });
        }
        let ids = project.items.iter().filter_map(|i| i.object.parse::<u64>().ok());
        let mut next_id = ids.max().unwrap_or(0).max(1_000_000);
        for p in new.placed {
            let item = &project.items[p.item];
            let t = transform(project, p, origin);
            let text = t.map(|v| format!("{v:.6}")).join(" ");
            let same = [t[2], t[5], t[8]]
                .iter()
                .zip(up[item.object.as_str()])
                .all(|(a, b)| (a - b).abs() < 1e-4);
            let object = if same {
                item.object.clone()
            } else {
                next_id += 1;
                plan.clones.push((item.object.clone(), next_id.to_string()));
                next_id.to_string()
            };
            let mut instance = match plan.first.entry(p.item) {
                Entry::Vacant(e) => {
                    e.insert((object.clone(), text));
                    nth[p.item]
                }
                Entry::Occupied(_) => {
                    plan.extra.push((object.clone(), text));
                    let n = count.entry(&item.object).or_default();
                    if same {
                        *n += 1;
                    }
                    n.saturating_sub(1)
                }
            };
            if !same {
                instance = 0;
            }
            plan.instances.push((object, instance));
        }
        plan
    }

    /// Copies XML through `edit`, which returns the event to write (or none), after any in its list.
    fn stream(&self, xml: impl BufRead, out: impl Write, edit: Edit) -> Result<()> {
        let mut r = Reader::from_reader(xml);
        let mut w = Writer::new(out);
        let mut buf = Vec::new();
        let mut state = State::default();
        let mut before = Vec::new();
        let mut copies = Copies::default();
        let clones = matches!(edit, Edit::RootModel | Edit::ModelSettings) && !self.clones.is_empty();
        loop {
            let ev = r.read_event_into(&mut buf)?;
            if matches!(ev, Event::Eof) {
                return Ok(());
            }
            let ev = if self.one_filament { one_filament(ev) } else { ev };
            let ev = match edit {
                Edit::RootModel => self.root_model(&mut state, ev, &mut before),
                Edit::ModelSettings => self.model_settings(&mut state, ev, &mut before),
                Edit::LayerGcode => layer_gcode(&mut state, ev),
                Edit::LayerRanges => layer_ranges(&mut state, ev),
                Edit::Mesh => Some(ev),
            };
            for b in before.drain(..) {
                w.write_event(b)?;
            }
            if let Some(ev) = ev {
                // New objects go last: other parts of the project count them in order.
                if clones
                    && matches!(&ev, Event::End(e) if matches!(e.local_name().into_inner(), "resources" | "config"))
                {
                    copies.write(&mut w)?;
                }
                if clones {
                    copies.see(&self.clones, &ev)?;
                }
                w.write_event(ev)?;
            }
            buf.clear();
        }
    }

    fn root_model<'e>(
        &self,
        s: &mut State,
        ev: Event<'e>,
        before: &mut Vec<Event<'static>>,
    ) -> Option<Event<'e>> {
        match ev {
            Event::Start(e) if local(&e) == "item" => Some(Event::Start(self.item(s, &e))),
            Event::Empty(e) if local(&e) == "item" => Some(Event::Empty(self.item(s, &e))),
            Event::End(e) if e.local_name().into_inner() == "build" => {
                for (object, text) in &self.extra {
                    let mut i = BytesStart::new("item");
                    i.push_attribute(("objectid", object.as_str()));
                    i.push_attribute(("transform", text.as_str()));
                    i.push_attribute(("printable", "1"));
                    before.push(Event::Empty(i));
                }
                Some(Event::End(e))
            }
            ev => Some(ev),
        }
    }

    fn item(&self, s: &mut State, e: &BytesStart<'_>) -> BytesStart<'static> {
        let at = s.items;
        s.items += 1;
        let placed = self.first.get(&at);
        let mut new = BytesStart::new(e.name().into_inner().to_string());
        for a in e.attributes().flatten() {
            let key = a.key.local_name();
            if !(key.as_ref() == "printable"
                || matches!(key.as_ref(), "transform" | "objectid") && placed.is_some())
            {
                new.push_attribute(a);
            }
        }
        if let Some((object, t)) = placed {
            new.push_attribute(("objectid", object.as_str()));
            new.push_attribute(("transform", t.as_str()));
        }
        new.push_attribute(("printable", if placed.is_some() { "1" } else { "0" }));
        new
    }

    fn model_settings<'e>(
        &self,
        s: &mut State,
        ev: Event<'e>,
        before: &mut Vec<Event<'static>>,
    ) -> Option<Event<'e>> {
        // Every plate's object list goes; ours is written at its end.
        if s.skipping > 0 {
            match ev {
                Event::Start(_) => s.skipping += 1,
                Event::End(_) => s.skipping -= 1,
                _ => {}
            }
            return None;
        }
        match &ev {
            Event::Start(e) => match local(e) {
                "plate" => s.in_plate = true,
                "model_instance" if s.in_plate => {
                    s.skipping = 1;
                    return None;
                }
                _ => {}
            },
            Event::Empty(e) if local(e) == "model_instance" => return None,
            Event::End(e) if e.local_name().into_inner() == "plate" => {
                if s.plate == self.plate {
                    for (k, (object, instance)) in self.instances.iter().enumerate() {
                        before.push(Event::Start(BytesStart::new("model_instance")));
                        for (key, value) in [
                            ("object_id", object.clone()),
                            ("instance_id", instance.to_string()),
                            ("identify_id", (90_001 + k).to_string()),
                        ] {
                            let mut m = BytesStart::new("metadata");
                            m.push_attribute(("key", key));
                            m.push_attribute(("value", value.as_str()));
                            before.push(Event::Empty(m));
                        }
                        before.push(Event::End(BytesEnd::new("model_instance")));
                    }
                }
                s.plate += 1;
                s.in_plate = false;
            }
            _ => {}
        }
        Some(ev)
    }
}

/// Keeps the `<object>`s that are cloned, to write them again under their new ids.
#[derive(Default)]
struct Copies {
    done: Vec<(BytesStart<'static>, Vec<u8>)>,
    /// The one being read: its start tags, what's in it so far, and how deep we are.
    open: Option<(Vec<BytesStart<'static>>, Writer<Vec<u8>>, usize)>,
}

impl Copies {
    fn see(&mut self, clones: &[(String, String)], ev: &Event<'_>) -> Result<()> {
        if let Some((_, body, depth)) = &mut self.open {
            match ev {
                Event::Start(_) => *depth += 1,
                Event::End(_) => *depth -= 1,
                _ => {}
            }
            if *depth > 0 {
                body.write_event(ev.borrow())?;
            } else if let Some((starts, body, _)) = self.open.take() {
                let body = body.into_inner();
                self.done.extend(starts.into_iter().map(|s| (s, body.clone())));
            }
            return Ok(());
        }
        let Event::Start(e) = ev else {
            return Ok(());
        };
        let Some(id) = attr(e, "id").filter(|_| local(e) == "object") else {
            return Ok(());
        };
        let starts: Vec<_> = clones
            .iter()
            .filter(|(from, _)| *from == id)
            .map(|(_, to)| {
                let mut new = BytesStart::new(e.name().into_inner().to_string());
                new.push_attribute(("id", to.as_str()));
                for a in e.attributes().flatten() {
                    if !matches!(a.key.local_name().as_ref(), "id" | "UUID") {
                        new.push_attribute(a);
                    }
                }
                new
            })
            .collect();
        if !starts.is_empty() {
            self.open = Some((starts, Writer::new(Vec::new()), 1));
        }
        Ok(())
    }

    fn write(&mut self, w: &mut Writer<impl Write>) -> Result<()> {
        for (start, body) in self.done.drain(..) {
            let end = start.to_end().into_owned();
            w.write_event(Event::Start(start))?;
            w.get_mut().write_all(&body)?;
            w.write_event(Event::End(end))?;
        }
        Ok(())
    }
}

/// Leaves out filament changes; pauses and custom G-code stay.
fn layer_gcode<'e>(s: &mut State, ev: Event<'e>) -> Option<Event<'e>> {
    if s.skipping > 0 {
        match ev {
            Event::Start(_) => s.skipping += 1,
            Event::End(_) => s.skipping -= 1,
            _ => {}
        }
        return None;
    }
    let change =
        |e: &BytesStart<'_>| local(e) == "layer" && attr(e, "gcode").is_some_and(|g| g == "tool_change");
    match &ev {
        Event::Empty(e) if change(e) => None,
        Event::Start(e) if change(e) => {
            s.skipping = 1;
            None
        }
        _ => Some(ev),
    }
}

fn layer_ranges<'e>(s: &mut State, ev: Event<'e>) -> Option<Event<'e>> {
    match &ev {
        Event::Start(e) if local(e) == "option" => {
            s.in_filament_option = attr(e, "opt_key").is_some_and(|k| is_filament_key(&k));
        }
        Event::Text(_) if s.in_filament_option => {
            return Some(Event::Text(quick_xml::events::BytesText::new("0")));
        }
        Event::End(_) => s.in_filament_option = false,
        _ => {}
    }
    Some(ev)
}

/// Assigns painted triangles and filament settings to the one filament.
fn one_filament(ev: Event<'_>) -> Event<'_> {
    fn painted(e: &BytesStart<'_>) -> bool {
        local(e) == "triangle" && e.attributes_raw().contains("paint_color")
    }
    fn other(e: &BytesStart<'_>) -> bool {
        local(e) == "metadata"
            && attr(e, "key").is_some_and(|k| is_filament_key(&k))
            && attr(e, "value")
                .and_then(|v| v.trim().parse::<i64>().ok())
                .is_some_and(|v| v > 1)
    }
    fn fix(e: &BytesStart<'_>) -> BytesStart<'static> {
        let mut new = BytesStart::new(e.name().into_inner().to_string());
        let meta = local(e) == "metadata";
        for a in e.attributes().flatten() {
            match a.key.local_name().as_ref() {
                "paint_color" => {}
                "value" if meta => new.push_attribute(("value", "1")),
                _ => new.push_attribute(a),
            }
        }
        new
    }
    match ev {
        Event::Empty(e) if painted(&e) || other(&e) => Event::Empty(fix(&e)),
        Event::Start(e) if painted(&e) || other(&e) => Event::Start(fix(&e)),
        ev => ev,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::layout::NO_TURN;

    fn fixture(name: &str) -> std::path::PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures")
            .join(name)
    }

    fn machine() -> Profile {
        json!({
            "name": "Small", "printable_area": ["0x0", "120x0", "120x120", "0x120"],
            "printable_height": "120", "bed_exclude_area": ["0x0"]
        })
        .as_object()
        .unwrap()
        .clone()
    }

    fn entry(path: &Path, name: &str) -> String {
        let raw = read_config(&mut open(path).unwrap(), name).unwrap().unwrap();
        String::from_utf8(raw).unwrap()
    }

    #[test]
    fn reads_plates_objects_and_the_bed() {
        assert!(is_project(&fixture("plates.3mf")));
        let p = Project::read(&fixture("plates.3mf")).unwrap();
        assert_eq!(p.bed.as_ref().unwrap().size(), [256.0, 256.0]);
        assert_eq!(p.printer.as_deref(), Some("Bambu Lab X1 Carbon 0.4 nozzle"));
        let names: Vec<&str> = p.items.iter().map(|i| i.name.as_str()).collect();
        assert_eq!(names, ["bracket", "long bar", "lid", "knob"]);
        let on: Vec<&[usize]> = p.plates.iter().map(|p| &p.items[..]).collect();
        assert_eq!(on, [&[0, 1][..], &[2], &[3]]);
        assert_eq!(p.plates[1].name, "Plate 2");
        assert_eq!(p.meshes[1].triangles.len(), 12);
        assert_eq!(p.meshes[1].bounds().1, [20.0, 5.0, 2.5]);

        // What Orca itself writes, with the mesh shifted by its component.
        let c = Project::read(&fixture("cube.3mf")).unwrap();
        assert_eq!(c.meshes[0].bounds(), ([0.0; 3], [20.0; 3]));
        assert_eq!((c.items.len(), c.plates.len()), (1, 1));
    }

    #[test]
    fn rewrites_one_plate_for_another_bed() {
        let src = fixture("plates.3mf");
        let project = Project::read(&src).unwrap();
        let machine = machine();
        let bed = Bed::from_profile(&machine).unwrap();
        let at = |item, x, y| Placed {
            item,
            x,
            y,
            rot: NO_TURN,
        };
        // Plate 2 gets the knob (from plate 3) twice and the bar (from plate 1).
        let placed = [at(3, 30.0, 40.0), at(1, 60.0, 90.0), at(3, 80.0, 40.0)];
        let dir = tempfile::tempdir().unwrap();
        let dest = dir.path().join("placed.3mf");
        let mut new = NewLayout {
            plate: 2,
            placed: &placed,
            bed: &bed,
            machine: &machine,
            keep_settings: false,
            tower: None,
        };
        rewrite(&src, &dest, &project, &new).unwrap();

        let r = Project::read(&dest).unwrap();
        assert_eq!(r.bed.as_ref(), Some(&bed), "Orca sees this printer's bed");
        assert_eq!(r.printer, None, "none of the project's own settings");
        let on: Vec<&[usize]> = r.plates.iter().map(|p| &p.items[..]).collect();
        assert_eq!(on, [&[][..], &[1, 3, 4], &[]]);
        assert_eq!(
            r.items.iter().map(|i| i.printable).collect::<Vec<_>>(),
            [false, true, false, true, true]
        );
        // Read back as this bed's plate 2, everything is where it was put, standing on the bed.
        let fit = crate::layout::fit(&r, 1, &bed, false);
        let got: Vec<(f64, f64)> = fit.items.iter().map(|p| (p.x, p.y)).collect();
        assert_eq!(got, [(60.0, 90.0), (30.0, 40.0), (80.0, 40.0)]);
        assert_eq!(r.items[1].offset[2], 2.5);
        // One filament: no other numbers, no painted colours.
        let settings = entry(&dest, MODEL_SETTINGS);
        assert!(settings.contains(r#"key="extruder" value="1""#));
        assert!(!settings.contains(r#"key="extruder" value="2""#), "{settings}");
        assert!(entry(&src, "3D/Objects/object_4.model").contains("paint_color"));
        assert!(!entry(&dest, "3D/Objects/object_4.model").contains("paint_color"));

        // With the project's own settings, those stay; only the bed is ours.
        new.keep_settings = true;
        new.tower = Some([12.5, 70.0]);
        rewrite(&src, &dest, &project, &new).unwrap();
        let config: Profile = serde_json::from_str(&entry(&dest, PROJECT_SETTINGS)).unwrap();
        assert_eq!(config["filament_type"].as_array().unwrap().len(), 4);
        assert_eq!(config["printable_area"], machine["printable_area"]);
        assert_eq!(config["bed_exclude_area"], json!(["0x0"]));
        let tower = |k: &str| config[k][1].as_str().unwrap().parse::<f64>().unwrap();
        assert_eq!([tower("wipe_tower_x"), tower("wipe_tower_y")], [12.5, 70.0]);
        assert!(entry(&dest, "3D/Objects/object_4.model").contains("paint_color"));
        assert!(entry(&dest, MODEL_SETTINGS).contains(r#"key="extruder" value="2""#));
    }

    #[test]
    fn filaments_in_use() {
        let mut found = BTreeSet::new();
        // Whole triangles: 1, 2, 3 and 18; then one split in two, painted 1 and 4.
        for code in ["4", "8", "0C", "FC", "0FC", "1C41"] {
            painted(code, &mut found);
        }
        assert_eq!(found.into_iter().collect::<Vec<_>>(), [1, 2, 3, 4, 18]);
        let xml = br#"<custom_gcodes_per_layer><plate><plate_info id="2"/>
            <layer top_z="1" extruder="3" gcode="tool_change"/><layer extruder="1" gcode="M600"/></plate>
            </custom_gcodes_per_layer>"#;
        assert_eq!(tool_changes(xml).unwrap(), HashMap::from([(2, vec![3])]));
        let xml =
            br#"<objects><object id="1"><range min_z="0" max_z="2"><option opt_key="extruder">4</option>
            <option opt_key="layer_height">0.1</option></range></object></objects>"#;
        assert_eq!(range_filaments(xml).unwrap(), BTreeSet::from([4]));
    }

    #[test]
    fn a_copy_tipped_differently_is_its_own_object() {
        let src = fixture("plates.3mf");
        let project = Project::read(&src).unwrap();
        let machine = machine();
        let bed = Bed::from_profile(&machine).unwrap();
        let half = std::f64::consts::FRAC_1_SQRT_2;
        let at = |x, rot| Placed {
            item: 1,
            x,
            y: 60.0,
            rot,
        };
        let turned = [half, 0.0, 0.0, half];
        let tipped = [half, half, 0.0, 0.0];
        let placed = [at(30.0, NO_TURN), at(60.0, turned), at(90.0, tipped)];
        let dir = tempfile::tempdir().unwrap();
        let dest = dir.path().join("placed.3mf");
        let new = NewLayout {
            plate: 1,
            placed: &placed,
            bed: &bed,
            machine: &machine,
            keep_settings: false,
            tower: None,
        };
        rewrite(&src, &dest, &project, &new).unwrap();
        let r = Project::read(&dest).unwrap();
        let on: Vec<&Item> = r.plates[0].items.iter().map(|i| &r.items[*i]).collect();
        assert_eq!(on.len(), 3);
        // A turn on the plate shares the object; a tip doesn't.
        assert_eq!(on[0].object, on[1].object);
        assert_ne!(on[0].object, on[2].object);
        assert!(on.iter().all(|i| i.name == "long bar" && i.printable));
        assert_eq!(on[2].offset[2], 5.0, "stands on its long side");

        // Also when the first instance is the tipped one.
        let placed = [at(30.0, tipped), at(60.0, NO_TURN)];
        rewrite(
            &src,
            &dest,
            &project,
            &NewLayout {
                placed: &placed,
                ..new
            },
        )
        .unwrap();
        let r = Project::read(&dest).unwrap();
        let on: Vec<&str> = r.plates[0]
            .items
            .iter()
            .map(|i| r.items[*i].object.as_str())
            .collect();
        assert!(on.len() == 2 && on[0] != on[1], "{on:?}");
    }

    fn edit(kind: Edit, xml: &str) -> String {
        let project = Project::read(&fixture("cube.3mf")).unwrap();
        let machine = machine();
        let bed = Bed::from_profile(&machine).unwrap();
        let plan = Plan::new(
            &project,
            &NewLayout {
                plate: 1,
                placed: &[],
                bed: &bed,
                machine: &machine,
                keep_settings: false,
                tower: None,
            },
        );
        let mut out = Vec::new();
        plan.stream(xml.as_bytes(), &mut out, kind).unwrap();
        String::from_utf8(out).unwrap()
    }

    #[test]
    fn pauses_stay_filament_changes_go() {
        let xml = r#"<custom_gcodes_per_layer><plate><plate_info id="1"/><layer top_z="1" type="2" extruder="2" gcode="tool_change"/><layer top_z="2" type="1" extruder="1" gcode="PAUSE"/><mode value="MultiAsSingle"/></plate></custom_gcodes_per_layer>"#;
        let out = edit(Edit::LayerGcode, xml);
        assert!(
            out.contains("PAUSE") && out.contains("plate_info") && !out.contains("tool_change"),
            "{out}"
        );
        let xml = r#"<range><option opt_key="extruder">3</option><option opt_key="layer_height">0.1</option></range>"#;
        assert_eq!(
            edit(Edit::LayerRanges, xml),
            r#"<range><option opt_key="extruder">0</option><option opt_key="layer_height">0.1</option></range>"#
        );
    }

    /// A project of one model file, for broken ones.
    fn tiny(model: &str) -> std::result::Result<Project, ProjectError> {
        let mut m = Models::default();
        m.read(ROOT_MODEL, model.as_bytes())?;
        Project::build(m, Settings::default(), Profile::new(), &Changes::default())
    }

    #[test]
    fn broken_projects_are_errors() {
        let mesh = r#"<mesh><vertices><vertex x="0" y="0" z="0"/><vertex x="1" y="0" z="0"/><vertex x="0" y="1" z="0"/></vertices><triangles><triangle v1="0" v2="1" v3="2"/></triangles></mesh>"#;
        let ok = format!(
            r#"<model><resources><object id="1">{mesh}</object></resources><build><item objectid="1"/></build></model>"#
        );
        assert_eq!(tiny(&ok).unwrap().items[0].name, "object 1");
        for (what, xml) in [
            ("missing corner", ok.replace(r#"v3="2""#, r#"v3="7""#)),
            ("no object", ok.replace(r#"<item objectid="1"/>"#, "")),
            (
                "no object",
                ok.replace(r#"<item objectid="1"/>"#, r#"<item objectid="9"/>"#),
            ),
            (
                "broken transform",
                ok.replace("<item ", r#"<item transform="1 2 3" "#),
            ),
            ("without a usable x", ok.replace(r#"x="1""#, r#"x="one""#)),
            ("broken XML", ok.replace("</mesh>", "</mush>")),
            // An object made of itself.
            (
                "nested too deeply",
                ok.replace(mesh, r#"<components><component objectid="1"/></components>"#),
            ),
        ] {
            let e = tiny(&xml).unwrap_err().to_string();
            assert!(e.contains(what), "{what}: {e}");
        }
        assert!(!is_project(&fixture("profiles/Acme.json")));
    }

    #[test]
    fn unpacking_is_capped() {
        let mut c = Capped {
            inner: std::io::repeat(0),
            left: 1000,
        };
        assert!(c.read_to_end(&mut Vec::new()).is_err());
    }
}
