// The plate editor (templates/tabs/plate.html): draws the scene the slicer worker made of a model
// and lets you move, turn and pick what gets printed. WebGL2, no library. app.js loads it only when
// an editor is on the page. The worker checks the layout again on the exact mesh before slicing.

const MAX_PLACED = 64; // as the server's
const GAP = 5; // mm between objects when arranging, as the worker's
const SLACK = 0.02;
const TOWER_GAP = 3; // mm round a prime tower the editor places, as the worker's
const FOV = Math.tan((20 * Math.PI) / 180);

// ── maths ───────────────────────────────────────────────────────────
// 3×3 matrices are arrays of rows; turns are quaternions [w, x, y, z], applied after the file's own.
const mul = (m, p) => m.map((r) => r[0] * p[0] + r[1] * p[1] + r[2] * p[2]);
const product = (a, b) => a.map((r) => [0, 1, 2].map((c) => r[0] * b[0][c] + r[1] * b[1][c] + r[2] * b[2][c]));
const dot = (a, b) => a[0] * b[0] + a[1] * b[1] + a[2] * b[2];
const cross = (a, b) => [a[1] * b[2] - a[2] * b[1], a[2] * b[0] - a[0] * b[2], a[0] * b[1] - a[1] * b[0]];
const unit = (a) => a.map((v) => v / Math.hypot(...a));
const quat = (axis, deg) => {
  const h = (deg * Math.PI) / 360;
  return [Math.cos(h), ...axis.map((v) => v * Math.sin(h))];
};
const after = (a, b) => {
  const [w, x, y, z] = a;
  const [W, X, Y, Z] = b;
  const q = [
    w * W - x * X - y * Y - z * Z,
    w * X + x * W + y * Z - z * Y,
    w * Y - x * Z + y * W + z * X,
    w * Z + x * Y - y * X + z * W,
  ];
  return q.map((v) => v / Math.hypot(...q));
};
const matrix = ([w, x, y, z]) => [
  [1 - 2 * (y * y + z * z), 2 * (x * y - w * z), 2 * (x * z + w * y)],
  [2 * (x * y + w * z), 1 - 2 * (x * x + z * z), 2 * (y * z - w * x)],
  [2 * (x * z - w * y), 2 * (y * z + w * x), 1 - 2 * (x * x + y * y)],
];
const inverse = (m) => {
  const [a, b, c] = m;
  const cols = [cross(b, c), cross(c, a), cross(a, b)];
  const det = dot(a, cols[0]);
  return [0, 1, 2].map((r) => cols.map((v) => v[r] / det));
};

// ── the bed and footprints on it (as slicer-worker/src/layout.rs) ───
const box = (pts) => {
  const b = [Infinity, Infinity, -Infinity, -Infinity];
  for (const [x, y] of pts) {
    if (x < b[0]) b[0] = x;
    if (y < b[1]) b[1] = y;
    if (x > b[2]) b[2] = x;
    if (y > b[3]) b[3] = y;
  }
  return b;
};
const edges = (poly) => poly.map((p, i) => [p, poly[(i + 1) % poly.length]]);
const inside = (poly, [x, y]) => {
  let odd = false;
  for (const [a, b] of edges(poly)) {
    if (a[1] > y !== b[1] > y && x < ((b[0] - a[0]) * (y - a[1])) / (b[1] - a[1]) + a[0]) odd = !odd;
  }
  return odd;
};
const nearEdge = (poly, [x, y]) =>
  edges(poly).some(([a, b]) => {
    const [dx, dy] = [b[0] - a[0], b[1] - a[1]];
    const len = dx * dx + dy * dy;
    const t = len > 0 ? Math.min(1, Math.max(0, ((x - a[0]) * dx + (y - a[1]) * dy) / len)) : 0;
    return Math.hypot(x - a[0] - t * dx, y - a[1] - t * dy) <= SLACK;
  });
const overlap = (a, b) => {
  if (!a.length || !b.length) return false;
  const [p, q] = [box(a), box(b)];
  if (p[0] >= q[2] || q[0] >= p[2] || p[1] >= q[3] || q[1] >= p[3]) return false;
  const side = (o, u, v) => (u[0] - o[0]) * (v[1] - o[1]) - (u[1] - o[1]) * (v[0] - o[0]);
  const well = (poly, pt) => inside(poly, pt) && !nearEdge(poly, pt);
  const middle = (poly) => [0, 1].map((k) => poly.reduce((s, v) => s + v[k], 0) / poly.length);
  const eb = edges(b);
  return (
    edges(a).some(([u, v]) =>
      eb.some(([r, s]) => side(u, v, r) * side(u, v, s) < -1e-6 && side(r, s, u) * side(r, s, v) < -1e-6),
    ) ||
    [...b, middle(b)].some((pt) => well(a, pt)) ||
    a.some((pt) => well(b, pt))
  );
};
const hull = (pts) => {
  pts.sort((a, b) => a[0] - b[0] || a[1] - b[1]);
  const half = (list) => {
    const out = [];
    for (const p of list) {
      while (out.length > 1) {
        const [a, b] = out.slice(-2);
        if ((b[0] - a[0]) * (p[1] - a[1]) - (b[1] - a[1]) * (p[0] - a[0]) > 0) break;
        out.pop();
      }
      out.push(p);
    }
    out.pop();
    return out;
  };
  return [...half(pts), ...half(pts.reverse())];
};

/** The worker's wire format: a length, JSON, then each mesh's points and triangles. */
const decode = (buf) => {
  const len = new DataView(buf).getUint32(0, true);
  const scene = JSON.parse(new TextDecoder().decode(new Uint8Array(buf, 4, len)));
  let at = 4 + len;
  for (const m of scene.meshes) {
    m.pos = new Float32Array(buf, at, m.points * 3);
    at += m.pos.byteLength;
    m.tri = new Uint32Array(buf, at, m.triangles * 3);
    at += m.tri.byteLength;
  }
  // A cube of 1 mm for the prime tower and its brim.
  scene.cube = scene.meshes.length;
  scene.meshes.push({
    center: [0, 0, 0],
    pos: new Float32Array([0, 1, 2, 3, 4, 5, 6, 7].flatMap((i) => [i & 1, (i >> 1) & 1, i >> 2])),
    tri: new Uint32Array([
      0, 2, 1, 1, 2, 3, 4, 5, 6, 5, 7, 6, 0, 1, 4, 1, 5, 4, 2, 6, 3, 3, 6, 7, 0, 4, 2, 2, 4, 6, 1, 3, 5, 3, 7, 5,
    ]),
  });
  return scene;
};

// ── drawing ─────────────────────────────────────────────────────────
const MESH_VS = `#version 300 es
in vec3 p; uniform mat4 model, view; out vec3 w;
void main() { vec4 q = model * vec4(p, 1.0); w = q.xyz; gl_Position = view * q; }`;
const MESH_FS = `#version 300 es
precision highp float;
in vec3 w; uniform vec3 color, eye; out vec4 o;
void main() {
  vec3 n = normalize(cross(dFdx(w), dFdy(w)));
  if (dot(n, eye - w) < 0.0) n = -n;
  float l = 0.42 + 0.4 * max(dot(n, normalize(vec3(-0.4, -0.7, 1.0))), 0.0) + 0.25 * max(dot(n, normalize(vec3(0.9, 0.3, 0.4))), 0.0);
  o = vec4(color * l, 1.0);
}`;
const FLAT_VS = `#version 300 es
in vec3 p; uniform mat4 view; out vec2 w;
void main() { w = p.xy; gl_Position = view * vec4(p, 1.0); }`;
const FLAT_FS = `#version 300 es
precision highp float;
in vec2 w; uniform vec4 color, grid; out vec4 o;
float lines(float every) {
  vec2 d = abs(fract(w / every - 0.5) - 0.5) / fwidth(w / every);
  return 1.0 - min(min(d.x, d.y), 1.0);
}
void main() { o = mix(color, grid, grid.a * max(lines(10.0) * 0.45, lines(50.0))); }`;

class View {
  constructor(canvas, scene) {
    this.canvas = canvas;
    this.gl = canvas.getContext("webgl2", { antialias: true });
    if (!this.gl) throw new Error("This browser can't draw the plate (it has no WebGL 2).");
    this.scene = scene;
    this.az = 0.45;
    this.el = 0.8;
    const b = box(scene.bed.shape);
    this.target = [(b[0] + b[2]) / 2, (b[1] + b[3]) / 2, 0];
    this.radius = Math.hypot(b[2] - b[0], b[3] - b[1]) / 2;
    this.zoom = 1;
    this.start();
  }

  start() {
    const gl = this.gl;
    const program = (vs, fs, names) => {
      const p = gl.createProgram();
      for (const [type, src] of [[gl.VERTEX_SHADER, vs], [gl.FRAGMENT_SHADER, fs]]) {
        const s = gl.createShader(type);
        gl.shaderSource(s, src);
        gl.compileShader(s);
        gl.attachShader(p, s);
      }
      gl.bindAttribLocation(p, 0, "p");
      gl.linkProgram(p);
      return { p, ...Object.fromEntries(names.map((n) => [n, gl.getUniformLocation(p, n)])) };
    };
    this.solid = program(MESH_VS, MESH_FS, ["model", "view", "color", "eye"]);
    this.flat = program(FLAT_VS, FLAT_FS, ["view", "color", "grid"]);
    const buffers = (pos, tri) => {
      const vao = gl.createVertexArray();
      gl.bindVertexArray(vao);
      gl.bindBuffer(gl.ARRAY_BUFFER, gl.createBuffer());
      gl.bufferData(gl.ARRAY_BUFFER, pos, gl.STATIC_DRAW);
      gl.enableVertexAttribArray(0);
      gl.vertexAttribPointer(0, 3, gl.FLOAT, false, 0, 0);
      if (tri) {
        gl.bindBuffer(gl.ELEMENT_ARRAY_BUFFER, gl.createBuffer());
        gl.bufferData(gl.ELEMENT_ARRAY_BUFFER, tri, gl.STATIC_DRAW);
      }
      gl.bindVertexArray(null);
      return { vao, n: tri ? tri.length : pos.length / 3 };
    };
    this.meshes = this.scene.meshes.map((m) => buffers(m.pos, m.tri));
    const flat = (pts, z) => buffers(new Float32Array(pts.flatMap(([x, y]) => [x, y, z])));
    const { shape, exclude } = this.scene.bed;
    this.bed = flat(shape, -0.05);
    this.rim = flat(shape, 0.2);
    this.exclude = exclude.length ? flat(exclude, 0.05) : null;
    gl.enable(gl.DEPTH_TEST);
    gl.enable(gl.BLEND);
    gl.blendFunc(gl.SRC_ALPHA, gl.ONE_MINUS_SRC_ALPHA);
  }

  camera() {
    const [sa, ca, se, ce] = [Math.sin(this.az), Math.cos(this.az), Math.sin(this.el), Math.cos(this.el)];
    const back = [sa * ce, -ca * ce, se];
    const right = [ca, sa, 0];
    const up = [-se * sa, se * ca, ce];
    const aspect = this.canvas.width / Math.max(1, this.canvas.height);
    const dist = ((this.radius / FOV) * Math.max(1.1 / aspect, 1)) / this.zoom;
    const eye = this.target.map((t, i) => t + back[i] * dist);
    return { back, right, up, aspect, dist, eye };
  }

  /** The ray under a pointer: where it starts and its direction. */
  ray(e) {
    const c = this.camera();
    const r = this.canvas.getBoundingClientRect();
    const x = (((e.clientX - r.left) / r.width) * 2 - 1) * FOV * c.aspect;
    const y = (1 - ((e.clientY - r.top) / r.height) * 2) * FOV;
    return { from: c.eye, dir: unit([0, 1, 2].map((i) => c.right[i] * x + c.up[i] * y - c.back[i])) };
  }

  draw(objects) {
    const { gl, canvas } = this;
    const dpr = Math.min(2, window.devicePixelRatio || 1);
    const [w, h] = [canvas.clientWidth, canvas.clientHeight].map((v) => Math.max(1, Math.round(v * dpr)));
    if (canvas.width !== w || canvas.height !== h) [canvas.width, canvas.height] = [w, h];
    const css = getComputedStyle(canvas);
    const color = (name) => {
      const n = parseInt(css.getPropertyValue(name).trim().slice(1), 16);
      return [(n >> 16) & 255, (n >> 8) & 255, n & 255].map((v) => v / 255);
    };
    const c = this.camera();
    const [near, far] = [c.dist / 100, c.dist * 4 + this.radius * 8];
    const [A, B] = [(far + near) / (far - near), (-2 * far * near) / (far - near)];
    const rows = [
      [...c.right.map((v) => v / FOV / c.aspect), -dot(c.right, c.eye) / FOV / c.aspect],
      [...c.up.map((v) => v / FOV), -dot(c.up, c.eye) / FOV],
      [...c.back.map((v) => -v * A), dot(c.back, c.eye) * A + B],
      [...c.back.map((v) => -v), dot(c.back, c.eye)],
    ];
    const view = [0, 1, 2, 3].flatMap((k) => rows.map((r) => r[k]));

    gl.viewport(0, 0, w, h);
    gl.clearColor(...color("--bg"), 1);
    gl.clear(gl.COLOR_BUFFER_BIT | gl.DEPTH_BUFFER_BIT);
    gl.useProgram(this.flat.p);
    gl.uniformMatrix4fv(this.flat.view, false, view);
    const flat = (what, mode, rgba, grid = [0, 0, 0, 0]) => {
      gl.uniform4fv(this.flat.color, rgba);
      gl.uniform4fv(this.flat.grid, grid);
      gl.bindVertexArray(what.vao);
      gl.drawArrays(mode, 0, what.n);
    };
    flat(this.bed, gl.TRIANGLE_FAN, [...color("--bg-alt"), 1], [...color("--border-hi"), 1]);
    if (this.exclude) flat(this.exclude, gl.TRIANGLE_FAN, [...color("--err"), 0.35]);
    flat(this.rim, gl.LINE_LOOP, [...color("--fg"), 1]);

    gl.useProgram(this.solid.p);
    gl.uniformMatrix4fv(this.solid.view, false, view);
    gl.uniform3fv(this.solid.eye, c.eye);
    for (const o of objects) {
      const t = o.origin();
      gl.uniformMatrix4fv(this.solid.model, false, [
        ...[0, 1, 2].flatMap((k) => [...o.m.map((r) => r[k]), 0]),
        ...t,
        1,
      ]);
      gl.uniform3fv(this.solid.color, color(o.bad ? "--err" : o.selected ? "--accent" : o.clash ? "--warn" : o.color));
      const m = this.meshes[o.mesh];
      gl.bindVertexArray(m.vao);
      gl.drawElements(gl.TRIANGLES, m.n, gl.UNSIGNED_INT, 0);
    }
    gl.bindVertexArray(null);
  }
}

// ── the editor ──────────────────────────────────────────────────────
class Obj {
  color = "--info";

  constructor(scene, { item, x, y, rot }) {
    Object.assign(this, { scene, item, x, y, mesh: scene.items[item]?.mesh ?? scene.cube });
    this.turn(rot);
  }

  turn(rot) {
    this.rot = rot;
    this.m = product(matrix(rot), this.scene.items[this.item].linear);
    const { pos, center } = this.scene.meshes[this.mesh];
    this.c = mul(this.m, center);
    const pts = [];
    let [lo, hi] = [Infinity, -Infinity];
    for (let i = 0; i < pos.length; i += 3) {
      const p = mul(this.m, [pos[i], pos[i + 1], pos[i + 2]]);
      if (p[2] < lo) lo = p[2];
      if (p[2] > hi) hi = p[2];
      pts.push([p[0] - this.c[0], p[1] - this.c[1]]);
    }
    this.hull = hull(pts);
    this.box = box(this.hull);
    this.low = lo;
    this.height = hi - lo;
  }

  origin() {
    return [this.x - this.c[0], this.y - this.c[1], -this.low];
  }

  outline(x = this.x, y = this.y) {
    return this.hull.map((p) => [p[0] + x, p[1] + y]);
  }

  /** The nearest hit of a ray: its distance and the face's normal (towards the viewer). */
  hit({ from, dir }) {
    const inv = inverse(this.m);
    const t0 = this.origin();
    const o = mul(inv, from.map((v, i) => v - t0[i]));
    const d = mul(inv, dir);
    const { pos, tri } = this.scene.meshes[this.mesh];
    const at = (i) => [pos[3 * i], pos[3 * i + 1], pos[3 * i + 2]];
    let best = null;
    for (let i = 0; i < tri.length; i += 3) {
      const a = at(tri[i]);
      const b = at(tri[i + 1]);
      const c = at(tri[i + 2]);
      const e1 = [b[0] - a[0], b[1] - a[1], b[2] - a[2]];
      const e2 = [c[0] - a[0], c[1] - a[1], c[2] - a[2]];
      const h = cross(d, e2);
      const det = dot(e1, h);
      if (Math.abs(det) < 1e-12) continue;
      const s = [o[0] - a[0], o[1] - a[1], o[2] - a[2]];
      const u = dot(s, h) / det;
      if (u < 0 || u > 1) continue;
      const q = cross(s, e1);
      const v = dot(d, q) / det;
      if (v < 0 || u + v > 1) continue;
      const t = dot(e2, q) / det;
      if (t > 0 && (!best || t < best.t)) best = { t, e1, e2 };
    }
    if (!best) return null;
    const n = unit(cross(mul(this.m, best.e1), mul(this.m, best.e2)));
    return { t: best.t, normal: dot(n, dir) > 0 ? n.map((v) => -v) : n };
  }
}

const NO_TURN = [1, 0, 0, 0];

/** A box standing at its corner `x`, `y`, turned about it. */
class Block extends Obj {
  color = "--dim";

  constructor(scene, at, corner, size) {
    super(scene, { item: null, x: at[0], y: at[1], rot: quat([0, 0, 1], scene.tower.angle) });
    this.corner = corner;
    this.m = this.m.map((r) => r.map((v, k) => v * size[k]));
    this.height = size[2];
  }

  origin() {
    const by = mul(matrix(this.rot), [this.corner, this.corner, 0]);
    return [this.x + by[0], this.y + by[1], 0];
  }

  turn(rot) {
    Object.assign(this, { rot, m: matrix(rot), c: [0, 0, 0], low: 0 });
  }
}

/** The prime tower Orca prints beside a plate with several filaments (slicer-worker/src/tower.rs). */
class Tower extends Block {
  constructor(scene, at, [w, d, brim], height) {
    super(scene, at, 0, [w, d, height]);
    Object.assign(this, { w, d, brim });
    this.hull = this.around(0);
    this.box = box(this.hull);
    this.skirt = new Block(scene, at, -brim, [w + 2 * brim, d + 2 * brim, 0.3]);
  }

  /** Its outline from its corner, brim included, `gap` wider. */
  around(gap) {
    const [a, x, y] = [-this.brim - gap, this.w + this.brim + gap, this.d + this.brim + gap];
    return [[a, a], [x, a], [x, y], [a, y]].map((p) => mul(this.turned, [...p, 0]).slice(0, 2));
  }

  get turned() {
    return matrix(this.rot);
  }

  parts() {
    Object.assign(this.skirt, { x: this.x, y: this.y, bad: this.bad, selected: this.selected });
    return [this, this.skirt];
  }
}

class Editor {
  constructor(root, scene) {
    this.root = root;
    this.scene = scene;
    this.$ = (s) => root.querySelector(s);
    this.canvas = this.$("canvas");
    this.view = new View(this.canvas, scene);
    this.objects = [];
    this.tower = null;
    this.selected = null;
    this.kept = new Map(); // what each plate looked like when another was picked
    this.pointers = new Map();
    const b = box(scene.bed.shape);
    this.bedBox = b;
    this.mid = [(b[0] + b[2]) / 2, (b[1] + b[3]) / 2];
    this.quit = new AbortController();
    this.controls();
    this.pointing();
    this.begin();
  }

  name(item) {
    const n = this.scene.items[item].name;
    return /^model(\.\w+)?$/.test(n) ? this.root.dataset.model : n;
  }

  // ── what's on the plate ──
  begin() {
    const { plate, placement, copies, tower } = this.root.dataset;
    const { plates, items } = this.scene;
    this.plate = plates.find((p) => p.id === Number(plate)) ?? plates[0];
    const select = this.$("#plate-pick");
    select.replaceChildren(
      ...plates.map((p) => {
        const n = p.items.length;
        const label = `${p.id}${p.name ? ` · ${p.name}` : ""} (${n} object${n === 1 ? "" : "s"})`;
        return new Option(label, p.id, false, p === this.plate);
      }),
    );
    this.$("[data-plates]").hidden = plates.length < 2;
    const saved = placement ? JSON.parse(placement) : [];
    if (saved.length && saved.every((p) => p.item < items.length)) {
      this.how = null;
      this.towerAt = tower ? JSON.parse(tower) : null;
      this.towerSet = !!tower;
      this.objects = saved.map((p) => new Obj(this.scene, p));
    } else {
      this.fit();
      const n = Number(copies);
      if (n > 1) {
        this.objects = this.objects.flatMap((o) => Array.from({ length: n }, () => new Obj(this.scene, o)));
        this.objects.length = Math.min(this.objects.length, MAX_PLACED);
      }
      if (n > 1 || "arrange" in this.root.dataset) this.arrange();
    }
    if (this.objects.length === 1) this.selected = this.objects[0];
    this.changed();
  }

  /** The worker's own layout of the picked plate. */
  fit() {
    const { fit, at } = this.towered() ?? this.plate;
    const { items, dropped, how } = fit;
    this.towerAt = at ?? null;
    this.towerSet = false; // placed by hand, so left where it is
    this.how = how;
    this.dropped = dropped;
    this.selected = null;
    this.objects = items.map((p) => new Obj(this.scene, p));
  }

  pick(id) {
    const { objects, how, dropped, towerAt, towerSet } = this;
    this.kept.set(this.plate.id, { objects, how, dropped, towerAt, towerSet });
    this.plate = this.scene.plates.find((p) => p.id === id);
    const was = this.kept.get(id);
    this.selected = null;
    if (was) Object.assign(this, was);
    else this.fit();
    this.changed();
  }

  // ── the prime tower ──
  /** The worker's layout with a prime tower, for a job that keeps the project's filaments. */
  towered() {
    return "filaments" in this.root.dataset ? this.plate.towered : null;
  }

  /** `[width, depth, brim]` of the tower for what's on the plate now, or null. */
  towerSize() {
    const { sizes, step, alone, filament } = this.scene.tower;
    const n = this.objects.length;
    if (!("filaments" in this.root.dataset) || !sizes.length || !n || (alone && n > 1)) return null;
    const used = new Set(this.plate.filaments);
    for (const o of this.objects) for (const f of this.scene.items[o.item].filaments) used.add(f);
    if (used.size > 1 && filament) used.add(filament);
    this.used = used.size;
    const row = sizes[used.size - 1];
    const size = row?.[Math.min(row.length - 1, Math.ceil(this.tallest() / step - 1e-6))];
    return size?.[0] > 0 ? size : null;
  }

  tallest() {
    return Math.max(0, ...this.objects.map((o) => o.height));
  }

  /** The tower as it must be now. Unless it was put somewhere by hand, it gets out of the way. */
  standTower() {
    const size = this.towerSize();
    const selected = this.selected && this.selected === this.tower;
    const [lo, hi] = this.scene.tower.area ?? [];
    if (!size) {
      this.tower = null;
      if (selected) this.selected = null;
      return;
    }
    this.towerAt ??= this.plate.towered?.at ?? [lo[0], hi[1]];
    const t = new Tower(this.scene, this.towerAt, size, this.tallest());
    this.tower = t;
    if (selected) this.selected = t;
    if (!this.towerSet && !this.drag?.o) {
      this.towerAt = this.towerSpot(t, this.towerAt, this.objects) ?? this.towerAt;
      [t.x, t.y] = this.towerAt;
    }
  }

  moveTower(x, y) {
    Object.assign(this, { towerAt: [x, y], towerSet: true });
  }

  /** The free place nearest `want`, as `Tower::place`. */
  towerSpot(t, want, objects) {
    const [lo, hi] = this.scene.tower.area;
    const size = [t.w, t.d];
    const outlines = objects.map((o) => o.outline());
    const range = [];
    const near = [...want];
    for (const k of [0, 1]) {
      const [a, b] = [lo[k] + t.brim, hi[k] - t.brim - size[k]];
      if (b < a - SLACK) return null;
      const inset = Math.min(TOWER_GAP, Math.max(0, b - a) / 2);
      range.push([a + inset, Math.max(a, b) - inset]);
      if (want[k] < a || want[k] > Math.max(a, b)) near[k] = Math.min(range[k][1], Math.max(range[k][0], want[k]));
    }
    const clear = (hull, [x, y]) => {
      const here = hull.map((p) => [p[0] + x, p[1] + y]);
      return !outlines.some((o) => overlap(o, here));
    };
    if (this.holds(t, ...near) && clear(t.hull, near)) return near;
    const wide = t.around(TOWER_GAP);
    const b = this.bedBox;
    const step = Math.max(1, Math.max(b[2] - b[0], b[3] - b[1]) / 150);
    const along = ([from, to]) => {
      const n = Math.max(0, Math.floor((to - from) / step));
      return [...Array.from({ length: n + 1 }, (_, i) => from + i * step), to];
    };
    const [xs, ys] = range.map(along);
    const off = (p) => (p[0] - near[0]) ** 2 + (p[1] - near[1]) ** 2;
    const spots = xs.flatMap((x) => ys.map((y) => [x, y])).sort((p, q) => off(p) - off(q));
    return spots.find((p) => clear(wide, p) && this.holds(t, ...p)) ?? null;
  }

  holds(o, x = o.x, y = o.y) {
    const { shape, exclude, height } = this.scene.bed;
    if (o instanceof Tower) {
      const [lo, hi] = this.scene.tower.area;
      const ends = [[x, o.w], [y, o.d]];
      if (ends.some(([v, w], k) => v - o.brim < lo[k] - SLACK || v + w + o.brim > hi[k] + SLACK)) return false;
    }
    const pts = o.outline(x, y);
    return (
      o.height <= height + SLACK &&
      pts.every((p) => inside(shape, p) || nearEdge(shape, p)) &&
      !overlap(exclude, pts)
    );
  }

  /** Free spots for `o` beside `taken` boxes, nearest the middle first. */
  spot(o, taken) {
    const b = this.bedBox;
    const step = Math.max(1, Math.max(b[2] - b[0], b[3] - b[1]) / 150);
    if (!this.spots) {
      this.spots = [];
      const [nx, ny] = [Math.floor((b[2] - this.mid[0]) / step), Math.floor((b[3] - this.mid[1]) / step)];
      for (let i = -nx; i <= nx; i++) for (let j = -ny; j <= ny; j++) this.spots.push([i * step, j * step]);
      this.spots.sort((p, q) => Math.hypot(...p) - Math.hypot(...q));
    }
    const [x0, y0, x1, y1] = o.box;
    for (const [dx, dy] of this.spots) {
      const [x, y] = [this.mid[0] + dx, this.mid[1] + dy];
      const clear = taken.every(
        (t) => x + x0 - GAP >= t[2] || x + x1 + GAP <= t[0] || y + y0 - GAP >= t[3] || y + y1 + GAP <= t[1],
      );
      if (clear && this.holds(o, x, y)) return [x, y];
    }
    return null;
  }

  static at(o) {
    return [o.box[0] + o.x, o.box[1] + o.y, o.box[2] + o.x, o.box[3] + o.y];
  }

  /** Puts `o` in free space, a quarter turn round if that's what it takes. False: no room. */
  settle(o, taken) {
    const rot = o.rot;
    for (const turn of [null, quat([0, 0, 1], 90)]) {
      if (turn) o.turn(after(turn, rot));
      const p = this.spot(o, taken);
      if (p) {
        [o.x, o.y] = p;
        return true;
      }
    }
    o.turn(rot);
    return false;
  }

  /** Packs everything around the middle, biggest first. What has no room is left beside the bed. */
  arrange() {
    this.towerSet = false;
    this.towerAt = this.towered()?.at ?? this.towerAt;
    this.pack([]);
    const size = this.towerSize();
    if (!size) return;
    const [lo, hi] = this.scene.tower.area;
    const t = new Tower(this.scene, [0, 0], size, this.tallest());
    const want = this.towerAt ?? [lo[0], hi[1]];
    if (this.towerSpot(t, want, this.objects)) return;
    // No room left for the prime tower: the objects go around it.
    for (const corner of [want, lo, hi, [lo[0], hi[1]], [hi[0], lo[1]]]) {
      const at = this.towerSpot(t, corner, []);
      if (!at) return;
      [t.x, t.y] = this.towerAt = at;
      if (this.pack([Editor.at(t)])) return;
    }
  }

  /** False: something had no room. */
  pack(around) {
    const area = (o) => (o.box[2] - o.box[0]) * (o.box[3] - o.box[1]);
    const taken = [...around];
    const placed = [];
    let beside = this.bedBox[2] + GAP;
    for (const o of [...this.objects].sort((a, b) => area(b) - area(a))) {
      if (this.settle(o, taken)) {
        taken.push(Editor.at(o));
        placed.push(o);
      } else {
        o.x = beside - o.box[0];
        o.y = this.mid[1];
        beside += o.box[2] - o.box[0] + GAP;
      }
    }
    if (around.length) return placed.length === this.objects.length;
    const g = box(taken.flatMap((t) => [[t[0], t[1]], [t[2], t[3]]]));
    const by = [this.mid[0] - (g[0] + g[2]) / 2, this.mid[1] - (g[1] + g[3]) / 2];
    if (placed.length && placed.every((o) => this.holds(o, o.x + by[0], o.y + by[1]))) {
      for (const o of placed) {
        o.x += by[0];
        o.y += by[1];
      }
    }
    return placed.length === this.objects.length;
  }

  add(item, rot = NO_TURN) {
    if (this.objects.length >= MAX_PLACED) return;
    const o = new Obj(this.scene, { item, x: this.mid[0], y: this.mid[1], rot });
    this.settle(o, [...this.objects, ...(this.tower ? [this.tower] : [])].map(Editor.at));
    this.objects.push(o);
    this.selected = o;
    this.changed();
  }

  remove(o) {
    this.objects = this.objects.filter((p) => p !== o);
    if (this.selected === o) this.selected = null;
    this.changed();
  }

  // ── the page around it ──
  changed() {
    const { bed, source, items, plates } = this.scene;
    this.standTower();
    for (const o of this.objects) {
      o.bad = !this.holds(o);
      o.clash = false;
      o.selected = o === this.selected;
    }
    const outlines = this.objects.map((o) => o.outline());
    this.objects.forEach((a, i) => {
      for (let j = i + 1; j < this.objects.length; j++) {
        if (overlap(outlines[i], outlines[j])) a.clash = this.objects[j].clash = true;
      }
    });

    const t = this.tower;
    const inTower = t ? this.objects.filter((_, i) => overlap(outlines[i], t.outline())) : [];
    if (t) {
      t.selected = t === this.selected;
      t.bad = inTower.length > 0 || !this.holds(t);
    }

    const notes = [];
    const names = (list) => [...new Set(list)].map((i) => this.name(i)).join(", ");
    const size = [this.bedBox[2] - this.bedBox[0], this.bedBox[3] - this.bedBox[1]];
    // A model without a project (an STL) comes through a default bed that means nothing.
    const other = source.printer && source.size && source.size.some((v, i) => Math.abs(v - size[i]) > 0.5);
    if (other) {
      const mm = (s) => s.map((v) => Math.round(v)).join("×");
      const what = { arranged: ", with its objects laid out again to fit", centred: ", moved to the middle", kept: "" };
      notes.push(["info", `Made for ${source.printer} (${mm(source.size)} mm); shown on this printer's ${mm(size)} mm bed${what[this.how] ?? ""}.`]);
    } else if (this.how === "arranged") {
      notes.push(["info", "The file's own layout doesn't fit this bed, so the objects are laid out again."]);
    }
    const missing = (this.dropped ?? []).filter((i) => !this.objects.some((o) => o.item === i));
    if (missing.length) notes.push(["warn", `No room on this bed for ${names(missing)}. Turn or take off others, or print it separately.`]);
    const tall = this.objects.filter((o) => o.height > bed.height + SLACK);
    if (tall.length) notes.push(["err", `Too tall for this printer (${Math.round(bed.height)} mm): ${names(tall.map((o) => o.item))}.`]);
    const off = this.objects.filter((o) => o.bad && !tall.includes(o));
    if (off.length) notes.push(["err", `Not fully on the plate: ${names(off.map((o) => o.item))}.`]);
    const clash = this.objects.filter((o) => o.clash);
    if (clash.length) notes.push(["warn", `Overlapping: ${names(clash.map((o) => o.item))}.`]);
    if (t) {
      const mm = [t.w, t.d].map((v) => Math.round(v + 2 * t.brim)).join("×");
      const [lo, hi] = this.scene.tower.area;
      const fits = [t.w, t.d].every((v, k) => v + 2 * t.brim <= hi[k] - lo[k] + SLACK);
      if (!fits) notes.push(["err", `The prime tower (${mm} mm) doesn't fit on this bed.`]);
      else if (inTower.length) notes.push(["err", `The prime tower (${mm} mm) needs a free place, but overlaps ${names(inTower.map((o) => o.item))}. Drag it clear, or arrange.`]);
      else if (t.bad) notes.push(["err", "The prime tower isn't fully on the plate."]);
      else notes.push(["info", `This plate changes between ${this.used} filaments, so a prime tower (about ${mm} mm, in grey) is printed beside it. Drag it where you like.`]);
    }
    if (!this.objects.length) notes.push(["warn", "Nothing is on the plate. Tick an object to print it."]);
    if (this.objects.length >= MAX_PLACED) notes.push(["warn", `${MAX_PLACED} objects is the most one job takes.`]);
    const list = notes.map(([cls, text]) => {
      const li = document.createElement("li");
      li.className = cls;
      li.textContent = text;
      return li;
    });
    const at = this.$("[data-notes]");
    if (at.textContent !== list.map((l) => l.textContent).join("")) at.replaceChildren(...list);

    // One row per copy on the plate, or an unticked one.
    const rows = (wanted) =>
      wanted.flatMap((item) => {
        const here = this.objects.filter((o) => o.item === item);
        return (here.length ? here : [null]).map((o) => this.row(item, o));
      });
    const mine = this.plate.items;
    const rest = items.map((_, i) => i).filter((i) => !mine.includes(i));
    this.fill(this.$("[data-objects]"), [...rows(mine), ...(t ? [this.towerRow()] : [])]);
    this.$("[data-others]").hidden = !rest.length;
    this.$("[data-others] summary").textContent = plates.length > 1 ? "from other plates" : "beside the plate";
    this.fill(this.$("[data-others] ul"), rows(rest));
    if (rest.some((i) => this.objects.some((o) => o.item === i))) this.$("[data-others]").open = true;

    this.describe();
    const form = this.$("form");
    const n = (v, d) => Number(v.toFixed(d));
    form.elements.plate.value = this.plate.id;
    form.elements.placement.value = JSON.stringify(
      this.objects.map((o) => ({ item: o.item, x: n(o.x, 4), y: n(o.y, 4), rot: o.rot.map((v) => n(v, 9)) })),
    );
    form.elements.tower.value = t ? JSON.stringify([n(t.x, 3), n(t.y, 3)]) : "";
    form.querySelector("button.primary").disabled = !this.objects.length || t?.bad || this.objects.some((o) => o.bad);
    this.redraw();
  }

  /** Replaces a list, keeping the keyboard focus on the same row. */
  fill(ul, rows) {
    const focus = [...ul.querySelectorAll("input, button")].indexOf(document.activeElement);
    ul.replaceChildren(...rows);
    if (focus >= 0) ul.querySelectorAll("input, button")[focus]?.focus({ preventScroll: true });
  }

  row(item, o) {
    const li = document.createElement("li");
    const tick = document.createElement("input");
    tick.type = "checkbox";
    tick.checked = !!o;
    tick.disabled = !o && this.objects.length >= MAX_PLACED;
    tick.ariaLabel = `print ${this.name(item)}`;
    tick.addEventListener("change", () => (o ? this.remove(o) : this.add(item)));
    const name = document.createElement("button");
    name.type = "button";
    name.textContent = this.name(item);
    if (o) name.ariaPressed = String(o.selected);
    name.addEventListener("click", () => (o ? this.select(o) : this.add(item)));
    li.append(tick, name);
    return li;
  }

  towerRow() {
    const li = document.createElement("li");
    const name = document.createElement("button");
    name.type = "button";
    name.textContent = "prime tower";
    name.ariaPressed = String(this.tower.selected);
    name.addEventListener("click", () => this.select(this.tower));
    li.append(name);
    return li;
  }

  select(o) {
    this.selected = o;
    this.changed();
  }

  describe() {
    const o = this.selected;
    const set = this.$("[data-selected]");
    set.disabled = !o;
    set.querySelector("legend").textContent = !o ? "nothing selected" : o === this.tower ? "prime tower" : this.name(o.item);
    // It only moves.
    for (const b of set.querySelectorAll("[data-step], [data-do]")) b.disabled = !!o && o === this.tower && b.dataset.do !== "centre";
    const mm = o && [o.box[2] - o.box[0], o.box[3] - o.box[1], o.height].map((v) => v.toFixed(1));
    this.$("[data-size]").textContent = o ? `${mm.join(" × ")} mm` : "Tap an object, or its name.";
    for (const k of ["x", "y"]) {
      const input = this.$(`[data-pos="${k}"]`);
      if (input !== document.activeElement) input.value = o ? o[k].toFixed(2) : "";
    }
  }

  redraw() {
    this.frame ??= requestAnimationFrame(() => {
      this.frame = null;
      if (!this.quit.signal.aborted) this.view.draw([...this.objects, ...(this.tower?.parts() ?? [])]);
    });
  }

  turnBy(axis, deg) {
    this.selected.turn(after(quat(axis, deg), this.selected.rot));
    this.changed();
  }

  act(what) {
    const o = this.selected;
    const step = Math.min(180, Math.abs(Number(this.$("[data-step]").value)) || 90);
    const axis = { x: [1, 0, 0], y: [0, 1, 0], z: [0, 0, 1] }[what[0]];
    if (what === "top" || what === "front") {
      Object.assign(this.view, what === "top" ? { az: 0, el: Math.PI / 2 } : { az: 0.45, el: 0.8 });
      Object.assign(this.view, { zoom: 1, target: [...this.mid, 0] });
      return this.redraw();
    }
    if (o && o === this.tower && axis) return;
    if (what === "arrange") this.arrange();
    else if (what === "reset") this.fit();
    else if (!o) return;
    else if (axis && what.length === 2) return this.turnBy(axis, what[1] === "+" ? step : -step);
    else if (what === "centre" && o === this.tower) this.moveTower(...this.mid.map((m, i) => m - (o.box[i] + o.box[i + 2]) / 2));
    else if (what === "centre") [o.x, o.y] = this.mid.map((m, i) => m - (o.box[i] + o.box[i + 2]) / 2);
    else if (what === "unturn") o.turn(NO_TURN);
    else if (what === "copy") return this.add(o.item, o.rot);
    else if (what === "remove") return this.remove(o);
    this.changed();
  }

  // ── input ──
  controls() {
    const on = { signal: this.quit.signal };
    const { root, canvas } = this;
    root.addEventListener("click", (e) => {
      const b = e.target.closest("[data-do]");
      if (b) this.act(b.dataset.do);
    }, on);
    this.$("#plate-pick").addEventListener("change", (e) => this.pick(Number(e.target.value)), on);
    for (const k of ["x", "y"]) {
      this.$(`[data-pos="${k}"]`).addEventListener("input", (e) => {
        const v = e.target.valueAsNumber;
        if (!this.selected || !Number.isFinite(v) || Math.abs(v) >= 1e5) return;
        if (this.selected === this.tower) this.moveTower(...["x", "y"].map((j) => (j === k ? v : this.tower[j])));
        else this.selected[k] = v;
        this.changed();
      }, on);
    }
    const [turn, lay] = [this.$("[data-turn]"), this.$("[data-lay]")];
    turn.addEventListener("change", () => (lay.checked = false), on);
    lay.addEventListener("change", () => (turn.checked = false), on);
    canvas.addEventListener("keydown", (e) => {
      if (e.ctrlKey || e.metaKey || e.altKey || !this.selected) return;
      const by = e.shiftKey ? 10 : 1;
      const move = { ArrowLeft: [-by, 0], ArrowRight: [by, 0], ArrowUp: [0, by], ArrowDown: [0, -by] }[e.key];
      if (move) {
        const o = this.selected;
        if (o === this.tower) this.moveTower(o.x + move[0], o.y + move[1]);
        else [o.x, o.y] = [o.x + move[0], o.y + move[1]];
        this.changed();
      } else if (this.selected === this.tower) return;
      else if (e.key === "[" || e.key === "]") this.turnBy([0, 0, 1], e.key === "[" ? 5 : -5);
      else if (e.key === "Delete" || e.key === "Backspace") this.remove(this.selected);
      else return;
      e.preventDefault();
    }, on);
    canvas.addEventListener("webglcontextlost", (e) => e.preventDefault(), on);
    canvas.addEventListener("webglcontextrestored", () => {
      this.view.start();
      this.redraw();
    }, on);
    this.resize = new ResizeObserver(() => this.redraw());
    this.resize.observe(canvas);
    matchMedia("(prefers-color-scheme: light)").addEventListener("change", () => this.redraw(), on);
  }

  under(e) {
    const ray = this.view.ray(e);
    let best = null;
    for (const o of [...this.objects, ...(this.tower ? [this.tower] : [])]) {
      const hit = o.hit(ray);
      if (hit && (!best || hit.t < best.t)) best = { ...hit, o };
    }
    return best && { ...best, z: ray.from[2] + ray.dir[2] * best.t };
  }

  /** Where the pointer's ray crosses height `z`. */
  onPlane(e, z) {
    const { from, dir } = this.view.ray(e);
    const t = (z - from[2]) / dir[2];
    return t > 0 && t < 1e5 ? [from[0] + dir[0] * t, from[1] + dir[1] * t] : null;
  }

  pan(dx, dy) {
    const v = this.view;
    const c = v.camera();
    const mm = (2 * c.dist * FOV) / this.canvas.clientHeight;
    const reach = v.radius * 1.5;
    // Along the bed: "up" on screen is away from the viewer.
    const away = [-Math.sin(v.az), Math.cos(v.az)];
    const s = Math.max(0.3, Math.sin(v.el));
    v.target = v.target.map((t, i) => {
      if (i === 2) return t;
      const to = t - c.right[i] * dx * mm + (away[i] * dy * mm) / s;
      return Math.min(this.mid[i] + reach, Math.max(this.mid[i] - reach, to));
    });
  }

  pointing() {
    const on = { signal: this.quit.signal };
    const { canvas, view, pointers } = this;
    const zoom = (by) => (view.zoom = Math.min(20, Math.max(0.4, view.zoom * by)));
    canvas.addEventListener("contextmenu", (e) => e.preventDefault(), on);
    canvas.addEventListener("wheel", (e) => {
      e.preventDefault();
      zoom(Math.exp(-e.deltaY * (e.deltaMode ? 0.05 : 0.0015)));
      this.redraw();
    }, { ...on, passive: false });
    canvas.addEventListener("pointerdown", (e) => {
      canvas.setPointerCapture(e.pointerId);
      pointers.set(e.pointerId, [e.clientX, e.clientY]);
      this.drag = null;
      if (pointers.size > 1) return;
      if (e.button !== 0) {
        this.drag = { pan: true };
        return;
      }
      const hit = this.under(e);
      if (!hit) {
        this.drag = { from: [e.clientX, e.clientY] };
        return;
      }
      const o = hit.o;
      const lay = this.$("[data-lay]");
      if (lay.checked && o !== this.tower) {
        lay.checked = false;
        this.selected = o;
        this.layOn(o, hit.normal);
        return;
      }
      this.drag = { o, tower: o === this.tower, z: hit.z, grab: this.onPlane(e, hit.z), x: o.x, y: o.y, rot: o.rot };
      this.select(o);
    }, on);
    canvas.addEventListener("pointermove", (e) => {
      const was = pointers.get(e.pointerId);
      if (!was) return;
      const now = [e.clientX, e.clientY];
      const [dx, dy] = [now[0] - was[0], now[1] - was[1]];
      if (pointers.size === 2) {
        const still = [...pointers].find(([id]) => id !== e.pointerId)[1];
        const apart = (p) => Math.max(10, Math.hypot(p[0] - still[0], p[1] - still[1]));
        zoom(apart(now) / apart(was));
        this.pan(dx / 2, dy / 2);
      } else if (this.drag?.pan) {
        this.pan(dx, dy);
      } else if (this.drag?.o) {
        this.dragged(e);
      } else if (this.drag) {
        view.az -= dx * 0.008;
        view.el = Math.min(Math.PI / 2, Math.max(0.08, view.el + dy * 0.008));
      }
      pointers.set(e.pointerId, now);
      this.redraw();
    }, on);
    const up = (e) => {
      if (!pointers.delete(e.pointerId)) return;
      const from = this.drag?.from;
      // A tap on the background selects nothing.
      if (from && e.type === "pointerup" && Math.hypot(e.clientX - from[0], e.clientY - from[1]) < 4) this.select(null);
      const moved = this.drag?.o;
      this.drag = null;
      if (moved && this.tower) this.changed(); // the tower may have to get out of its way
    };
    canvas.addEventListener("pointerup", up, on);
    canvas.addEventListener("pointercancel", up, on);
  }

  dragged(e) {
    const { o, z, grab, x, y, rot } = this.drag;
    const p = this.onPlane(e, z);
    if (!p || !grab) return;
    if (this.$("[data-turn]").checked && !this.drag.tower) {
      const angle = (q) => (Math.atan2(q[1] - y, q[0] - x) * 180) / Math.PI;
      const by = Math.round((angle(p) - angle(grab)) / 5) * 5; // 5° steps
      if (by === this.drag.by) return;
      this.drag.by = by;
      o.turn(after(quat([0, 0, 1], by), rot));
    } else {
      const [, , w, d] = this.bedBox;
      const near = (v, k, span) => Math.min(this.mid[k] + span, Math.max(this.mid[k] - span, v));
      const to = [
        near(x + p[0] - grab[0], 0, (w - this.bedBox[0]) * 1.2),
        near(y + p[1] - grab[1], 1, (d - this.bedBox[1]) * 1.2),
      ];
      if (this.drag.tower) this.moveTower(...to);
      else [o.x, o.y] = to;
    }
    this.changed();
  }

  /** Turns `o` so that the face with this normal lies on the bed. */
  layOn(o, n) {
    const axis = cross(n, [0, 0, -1]);
    const sin = Math.hypot(...axis);
    const deg = (Math.atan2(sin, -n[2]) * 180) / Math.PI;
    o.turn(after(quat(sin > 1e-6 ? unit(axis) : [1, 0, 0], deg), o.rot));
    this.changed();
  }

  close() {
    this.quit.abort();
    this.resize.disconnect();
    this.view.gl.getExtension("WEBGL_lose_context")?.loseContext();
  }
}

export async function mount(root) {
  const say = root.querySelector("[data-say]");
  const retry = root.querySelector("[data-retry]");
  const fail = (text) => {
    say.textContent = `! ${text}`;
    say.className = "err";
    retry.hidden = false;
  };
  const gone = new AbortController();
  let editor = null;
  root.addEventListener("htmx:beforeCleanupElement", (e) => {
    if (e.target !== root) return;
    gone.abort();
    editor?.close();
  });
  const load = async () => {
    say.className = "";
    say.textContent = "Reading the model…";
    retry.hidden = true;
    try {
      const res = await fetch(root.dataset.scene, { signal: gone.signal });
      if (!res.ok || !res.headers.get("content-type")?.startsWith("application/octet-stream")) {
        const text = res.headers.get("content-type")?.startsWith("text/plain") ? await res.text() : "";
        return fail(text || "The model couldn't be loaded. Reload the page and try again.");
      }
      const scene = decode(await res.arrayBuffer());
      if (gone.signal.aborted) return;
      root.querySelector("[data-editor]").hidden = false;
      editor = new Editor(root, scene);
      say.hidden = true;
    } catch (e) {
      if (gone.signal.aborted) return;
      root.querySelector("[data-editor]").hidden = true;
      fail(e instanceof TypeError ? "Couldn't reach printpit. Check the connection and try again." : e.message);
      if (!(e instanceof TypeError)) console.error(e);
    }
  };
  retry.querySelector("button").addEventListener("click", load);
  await load();
}
