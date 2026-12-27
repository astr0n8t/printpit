//! The worker's API end to end, on a real socket, with `tests/fake-orca.sh` standing in for Orca.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use reqwest::StatusCode;
use reqwest::multipart::{Form, Part};
use serde_json::{Value, json};
use slicer_worker::api::{AppState, router};
use slicer_worker::config::{Config, LogFormat, Token};
use slicer_worker::library::Library;
use slicer_worker::orca;

const TOKEN: &str = "test-token-0123456789abcdef0123456789";

struct Worker {
    url: String,
    work: tempfile::TempDir,
    rec: tempfile::TempDir,
    http: reqwest::Client,
}

fn manifest() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

async fn start_with(f: impl FnOnce(&mut Config)) -> Worker {
    let work = tempfile::tempdir().unwrap();
    let mut config = Config {
        bind: "127.0.0.1:0".parse().unwrap(),
        token: Token::parse(TOKEN).unwrap(),
        orca: manifest().join("tests/fake-orca.sh"),
        step: manifest().join("tests/fake-step.sh"),
        profiles: manifest().join("tests/fixtures/profiles"),
        work_dir: work.path().to_path_buf(),
        timeout: Duration::from_secs(60),
        kill_grace: Duration::ZERO,
        max_model_bytes: 1024 * 1024,
        log_format: LogFormat::Pretty,
    };
    f(&mut config);
    let library = Library::load(&config.profiles).unwrap();
    let version = orca::probe_version(&config.orca, &config.work_dir).await;
    let app = router(AppState::new(config, library, version));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    // See the note in Cargo.toml. Fails harmlessly when another test got there first.
    let _ = rustls::crypto::ring::default_provider().install_default();
    Worker {
        url,
        work,
        rec: tempfile::tempdir().unwrap(),
        http: reqwest::Client::new(),
    }
}

async fn start() -> Worker {
    start_with(|_| {}).await
}

impl Worker {
    fn get(&self, path: &str) -> reqwest::RequestBuilder {
        self.http.get(format!("{}{path}", self.url)).bearer_auth(TOKEN)
    }

    fn post(&self, path: &str) -> reqwest::RequestBuilder {
        self.http.post(format!("{}{path}", self.url)).bearer_auth(TOKEN)
    }

    /// A fake model that makes fake-orca do `mode`, recording into `self.rec`.
    fn model(&self, mode: &str) -> Vec<u8> {
        format!("FAKE {mode} {}\n", self.rec.path().display()).into_bytes()
    }

    fn rec(&self, file: &str) -> String {
        std::fs::read_to_string(self.rec.path().join(file)).unwrap_or_default()
    }

    /// The standard request: Acme machine and process, shared-library PLA, then the model.
    fn form(&self, mode: &str) -> Form {
        Form::new()
            .text("machine", machine().to_string())
            .text("process", process().to_string())
            .text(
                "filament",
                json!({"name": "Generic PLA @System", "from": "system"}).to_string(),
            )
            .part("model", Part::bytes(self.model(mode)).file_name("benchy.STL"))
    }

    async fn slice(&self, form: Form) -> reqwest::Response {
        self.post("/v1/slice").multipart(form).send().await.unwrap()
    }

    /// No slice leaves anything behind in the work dir.
    async fn assert_work_dir_empty(&self) {
        wait_for("work dir to be cleaned up", || {
            std::fs::read_dir(self.work.path()).unwrap().next().is_none()
        })
        .await;
    }
}

fn machine() -> Value {
    json!({"name": "My Acme", "from": "User", "inherits": "Acme One 0.4 nozzle", "gcode_flavor": "klipper"})
}

fn process() -> Value {
    json!({"name": "0.20mm Standard @Acme", "from": "system", "compatible_printers": ["Someone Else"],
           "compatible_printers_condition": "nozzle_diameter[0]==0.6"})
}

async fn wait_for(what: &str, mut ok: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(10);
    while !ok() {
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

/// Gone, or a zombie nobody has reaped yet: either way, not running.
fn alive(pid: &str) -> bool {
    let stat = std::fs::read_to_string(format!("/proc/{}/stat", pid.trim())).unwrap_or_default();
    // `pid (comm) S ...`: the state follows the last ')'.
    stat.rsplit_once(')')
        .and_then(|(_, rest)| rest.split_whitespace().next())
        .is_some_and(|s| s != "Z" && s != "X")
}

async fn wait_dead(w: &Worker) {
    let (me, child) = (w.rec("self.pid"), w.rec("child.pid"));
    assert!(!me.is_empty() && !child.is_empty(), "fake orca never started");
    wait_for("the slicer's process group to die", || {
        !alive(&me) && !alive(&child)
    })
    .await;
}

async fn error(res: reqwest::Response) -> Value {
    res.json::<Value>().await.unwrap()
}

#[tokio::test]
async fn every_route_needs_the_token() {
    let w = start().await;
    for path in ["/v1/health", "/v1/info", "/v1/vendors/Acme", "/v1/nope"] {
        let res = w.http.get(format!("{}{path}", w.url)).send().await.unwrap();
        assert_eq!(res.status(), StatusCode::UNAUTHORIZED, "{path}");
        assert_eq!(res.headers()["www-authenticate"], "Bearer");
        let res = w
            .http
            .get(format!("{}{path}", w.url))
            .bearer_auth("test-token-0123456789abcdef012345678X")
            .send()
            .await
            .unwrap();
        assert_eq!(res.status(), StatusCode::UNAUTHORIZED, "{path}");
    }
    let res = w
        .http
        .post(format!("{}/v1/slice", w.url))
        .multipart(w.form("ok"))
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), StatusCode::UNAUTHORIZED);
    assert!(
        w.rec("args.txt").is_empty(),
        "the slicer must not run without the token"
    );
    assert_eq!(
        w.get("/v1/nope").send().await.unwrap().status(),
        StatusCode::NOT_FOUND
    );
}

#[tokio::test]
async fn health_and_info() {
    let w = start().await;
    let h: Value = w.get("/v1/health").send().await.unwrap().json().await.unwrap();
    assert_eq!(h, json!({"status": "ok", "orca_version": "9.9.9"}));
    let i: Value = w.get("/v1/info").send().await.unwrap().json().await.unwrap();
    assert_eq!(i["orca_version"], "9.9.9");
    assert_eq!(i["busy"], false);
    assert_eq!(i["max_model_mb"], 1);
    let vendors: Vec<_> = i["vendors"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v["name"].clone())
        .collect();
    assert_eq!(vendors, ["Acme", "Broken", "OrcaFilamentLibrary"]);
}

#[tokio::test]
async fn unhealthy_when_orca_cannot_run() {
    let w = start_with(|c| c.orca = "/nonexistent/orca-slicer".into()).await;
    let res = w.get("/v1/health").send().await.unwrap();
    assert_eq!(res.status(), StatusCode::SERVICE_UNAVAILABLE);
    let body = error(res).await;
    assert_eq!(body["status"], "error");
}

#[tokio::test]
async fn system_profiles() {
    let w = start().await;
    let idx: Value = w
        .get("/v1/vendors/Acme")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(idx["machines"][0]["name"], "Acme One 0.4 nozzle");
    assert_eq!(
        idx["processes"][0]["compatible_printers"],
        json!(["Acme One 0.4 nozzle"])
    );
    let p: Value = w
        .get("/v1/profiles/process/Acme/0.20mm%20Standard%20@Acme")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(p["wall_loops"], "3");
    assert_eq!(p["sparse_infill_density"], "15%");
    assert!(p.get("inherits").is_none());
    for path in [
        "/v1/vendors/Nope",
        "/v1/profiles/process/Acme/Nope",
        "/v1/profiles/printer/Acme/x",
        "/v1/profiles/machine/Nope/x",
    ] {
        let res = w.get(path).send().await.unwrap();
        assert_eq!(res.status(), StatusCode::NOT_FOUND, "{path}");
        assert_eq!(error(res).await["kind"], "not_found");
    }
    let res = w
        .get("/v1/profiles/machine/Broken/Loop%20A")
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), StatusCode::UNPROCESSABLE_ENTITY);
}

#[tokio::test]
async fn resolves_user_presets() {
    let w = start().await;
    let body = json!({"presets": [
        {"name": "My Acme", "from": "User", "inherits": "Acme One 0.4 nozzle", "printer_settings_id": "My Acme"},
        {"name": "Nameless?"},
    ]});
    let r: Value = w
        .post("/v1/profiles/resolve")
        .json(&body)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(r["results"][0]["kind"], "machine");
    assert_eq!(r["results"][0]["profile"]["gcode_flavor"], "klipper");
    assert_eq!(r["results"][0]["profile"]["inherits"], "Acme One 0.4 nozzle");
    assert!(r["results"][1]["error"].as_str().unwrap().contains("Nameless?"));
    let res = w.post("/v1/profiles/resolve").body("{nope").send().await.unwrap();
    assert_eq!(res.status(), StatusCode::BAD_REQUEST);
    let res = w
        .post("/v1/profiles/resolve")
        .json(&json!({"presets": [1]}))
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn slices_and_streams_gcode_with_stats() {
    let w = start().await;
    let res = w.slice(w.form("ok")).await;
    assert_eq!(res.status(), StatusCode::OK);
    let h = res.headers().clone();
    assert_eq!(h["content-type"], "text/x-gcode");
    assert_eq!(h["x-slice-print-time-s"], "595");
    assert_eq!(h["x-slice-filament-mm"], "1304.61");
    assert_eq!(h["x-slice-filament-g"], "3.89");
    assert_eq!(h["x-slice-layers"], "100");
    assert_eq!(h["x-orca-version"], "9.9.9");
    let body = res.text().await.unwrap();
    assert!(body.starts_with("; HEADER_BLOCK_START"));
    assert_eq!(h["content-length"], body.len().to_string());

    // Fixed file names only, relative to the job dir: no user text on the command line.
    let args: Vec<String> = w.rec("args.txt").lines().map(str::to_string).collect();
    assert_eq!(args.last().unwrap(), "model.stl");
    assert!(
        args.windows(2)
            .any(|a| a == ["--load-settings", "machine.json;process.json"])
    );
    assert!(
        args.windows(2)
            .any(|a| a == ["--load-filaments", "filament.json"])
    );
    assert!(!args.iter().any(|a| a.contains("benchy")));
    // The environment is cleared: the token never reaches Orca.
    let env = w.rec("env.txt");
    assert!(!env.contains(TOKEN));
    assert!(!env.contains("PRINTPIT"));
    assert!(env.contains("LC_ALL=C"));
    // Orca gets standalone presets (nothing to resolve), and the user machine, now its own system
    // printer, is made acceptable to the process.
    let p: Value = serde_json::from_str(&w.rec("process.json")).unwrap();
    assert_eq!(p["compatible_printers"], json!(["Someone Else", "My Acme"]));
    assert!(p.get("compatible_printers_condition").is_none());
    assert_eq!(p["type"], "process");
    let m: Value = serde_json::from_str(&w.rec("machine.json")).unwrap();
    assert_eq!(m["type"], "machine");
    let f: Value = serde_json::from_str(&w.rec("filament.json")).unwrap();
    assert_eq!(f["type"], "filament");
    for p in [&p, &m, &f] {
        assert_eq!(p["from"], "system");
        assert!(p.get("inherits").is_none());
    }
    // No plate anywhere: Orca's GUI default, not the CLI's Cool Plate.
    assert_eq!(m["curr_bed_type"], "High Temp Plate");
    assert_eq!(p["curr_bed_type"], "High Temp Plate");
    w.assert_work_dir_empty().await;
}

#[tokio::test]
async fn the_plate_comes_from_the_job_then_the_printer() {
    let w = start().await;
    let slice = |machine: Value, process: Value| {
        let form = Form::new()
            .text("machine", machine.to_string())
            .text("process", process.to_string())
            .text("filament", json!({"name": "PLA", "from": "system"}).to_string())
            .part("model", Part::bytes(w.model("ok")).file_name("part.stl"));
        w.slice(form)
    };
    let plate = |file: &str| -> String {
        let v: Value = serde_json::from_str(&w.rec(file)).unwrap();
        v["curr_bed_type"].as_str().unwrap_or_default().to_string()
    };
    // The printer model's default, from Orca's library.
    let acme = json!({"name": "My Acme", "printer_model": "Acme One"});
    assert_eq!(slice(acme.clone(), process()).await.status(), StatusCode::OK);
    assert_eq!(plate("machine.json"), "Textured PEI Plate");
    // The machine profile's own choice (legacy numbers too).
    let mut m = acme.clone();
    m["curr_bed_type"] = json!("2");
    assert_eq!(slice(m.clone(), process()).await.status(), StatusCode::OK);
    assert_eq!(plate("machine.json"), "Engineering Plate");
    // The job's, in the process, wins and reaches both files.
    let mut p = process();
    p["curr_bed_type"] = json!("Cool Plate");
    assert_eq!(slice(m, p).await.status(), StatusCode::OK);
    assert_eq!(plate("machine.json"), "Cool Plate");
    assert_eq!(plate("process.json"), "Cool Plate");
    w.assert_work_dir_empty().await;
}

#[tokio::test]
async fn system_machines_carry_their_models_default_plate() {
    let w = start().await;
    let res = w
        .get("/v1/profiles/machine/Acme/Acme%20One%200.4%20nozzle")
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), StatusCode::OK);
    let m: Value = res.json().await.unwrap();
    assert_eq!(m["default_bed_type"], "Textured PEI Plate");
}

#[tokio::test]
async fn options_reach_the_command_line() {
    let w = start().await;
    let form = Form::new()
        .text("machine", machine().to_string())
        .text(
            "options",
            json!({"orient": true, "plate": 2, "project_settings": true}).to_string(),
        )
        .part(
            "model",
            Part::bytes(fixture("plates.3mf")).file_name("project.3mf"),
        );
    let res = w.slice(form).await;
    assert_eq!(res.status(), StatusCode::OK);
    let gcode = res.text().await.unwrap();
    let args = gcode
        .split("; fake arguments: ")
        .nth(1)
        .unwrap()
        .lines()
        .next()
        .unwrap();
    assert!(
        args.contains("--load-settings machine.json --arrange 1 --orient 1"),
        "{args}"
    );
    assert!(args.contains("--slice 2"), "{args}");
    assert!(args.ends_with(" placed.3mf"), "{args}");
    assert!(
        !args.contains("process.json"),
        "project settings: our process isn't sent"
    );
}

#[tokio::test]
async fn slicer_failures_are_422_with_a_scrubbed_log() {
    let w = start().await;
    let res = w.slice(w.form("fail")).await;
    assert_eq!(res.status(), StatusCode::UNPROCESSABLE_ENTITY);
    let e = error(res).await;
    assert_eq!(e["kind"], "model");
    assert_eq!(e["code"], -6);
    assert_eq!(
        e["error"],
        "The input model file to the slicer can not be parsed."
    );
    let log = e["log_tail"].to_string();
    assert!(log.contains("fake orca working in . on model.stl"), "{log}");
    assert!(!log.contains(&w.work.path().display().to_string()), "{log}");
    w.assert_work_dir_empty().await;

    for (mode, kind) in [
        ("crash", "crashed"),
        ("noresult", "slicer"),
        ("nogcode", "slicer"),
    ] {
        let res = w.slice(w.form(mode)).await;
        assert_eq!(res.status(), StatusCode::UNPROCESSABLE_ENTITY, "{mode}");
        let e = error(res).await;
        assert_eq!(e["kind"], kind, "{mode}: {e}");
    }
    w.assert_work_dir_empty().await;
}

#[tokio::test]
async fn export_errors_carry_the_slicers_own_reason() {
    // Orca's result.json only says "Failed slicing the model"; the reason is on its stderr.
    let w = start().await;
    let res = w.slice(w.form("exportfail")).await;
    assert_eq!(res.status(), StatusCode::UNPROCESSABLE_ENTITY);
    let e = error(res).await;
    assert_eq!(e["kind"], "slicer");
    assert_eq!(e["code"], -100);
    assert_eq!(
        e["error"],
        "Failed to generate G-code for invalid custom G-code.\n\
         machine_end_gcode Parsing error at line 4: Not a variable name\n\
         G1 Z{nosuchvar} ; in .\n     ^"
    );
    let log: Vec<String> = serde_json::from_value(e["log_tail"].clone()).unwrap();
    let at = |l: &str| log.iter().position(|x| x == l);
    let marker = at("--- slicer output ---").expect("output section");
    assert!(
        at("found slicing or export error for partplate 1").unwrap() < marker,
        "{log:?}"
    );
    assert!(
        at("run found error, return -100, exit...").unwrap() > marker,
        "{log:?}"
    );
    assert!(
        !e.to_string().contains(&w.work.path().display().to_string()),
        "{e}"
    );
    w.assert_work_dir_empty().await;
}

#[tokio::test]
async fn timeout_kills_the_process_group() {
    let w = start_with(|c| c.timeout = Duration::from_millis(500)).await;
    let res = w.slice(w.form("sleep")).await;
    assert_eq!(res.status(), StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(error(res).await["kind"], "timeout");
    wait_dead(&w).await;
    w.assert_work_dir_empty().await;
}

#[tokio::test]
async fn client_disconnect_kills_the_slicer() {
    let w = start().await;
    let req = w
        .post("/v1/slice")
        .multipart(w.form("sleep"))
        .timeout(Duration::from_millis(1500))
        .send();
    assert!(
        req.await.is_err(),
        "the slice should still be running when the client gives up"
    );
    wait_dead(&w).await;
    w.assert_work_dir_empty().await;
}

#[tokio::test]
async fn one_slice_at_a_time() {
    let w = start().await;
    let first = tokio::spawn(w.post("/v1/slice").multipart(w.form("sleep")).send());
    wait_for("the first slice to start", || !w.rec("self.pid").is_empty()).await;
    let info: Value = w.get("/v1/info").send().await.unwrap().json().await.unwrap();
    assert_eq!(info["busy"], true);
    let res = w.slice(w.form("ok")).await;
    assert_eq!(res.status(), StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(res.headers()["retry-after"], "5");
    assert_eq!(error(res).await["kind"], "busy");
    // Dropping the first request frees the slot.
    first.abort();
    wait_dead(&w).await;
    wait_for("the slot to free up", || true).await;
    let mut ok = false;
    for _ in 0..50 {
        if w.slice(w.form("ok")).await.status() == StatusCode::OK {
            ok = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert!(ok, "the slot was never released");
    w.assert_work_dir_empty().await;
}

#[tokio::test]
async fn bad_uploads() {
    let w = start().await;
    let model = |name: &str| Part::bytes(w.model("ok")).file_name(name.to_string());
    let base = || {
        Form::new()
            .text("machine", machine().to_string())
            .text("process", process().to_string())
            .text("filament", json!({"name": "PLA"}).to_string())
    };
    let cases: Vec<(&str, Form, StatusCode)> = vec![
        ("no model", base(), StatusCode::BAD_REQUEST),
        (
            "wrong extension",
            base().part("model", model("benchy.exe")),
            StatusCode::BAD_REQUEST,
        ),
        (
            "no extension",
            base().part("model", model("benchy")),
            StatusCode::BAD_REQUEST,
        ),
        (
            "model not last",
            base().part("model", model("a.stl")).text("options", "{}"),
            StatusCode::BAD_REQUEST,
        ),
        (
            "unknown option",
            base()
                .text("options", r#"{"layer_height": 0.1}"#)
                .part("model", model("a.stl")),
            StatusCode::BAD_REQUEST,
        ),
        (
            "project settings on an STL",
            base()
                .text("options", r#"{"project_settings": true}"#)
                .part("model", model("a.stl")),
            StatusCode::BAD_REQUEST,
        ),
        (
            "no process",
            Form::new()
                .text("machine", machine().to_string())
                .text("filament", "{}")
                .part("model", model("a.stl")),
            StatusCode::BAD_REQUEST,
        ),
        (
            "profile not an object",
            base().text("machine", "[1]").part("model", model("a.stl")),
            StatusCode::BAD_REQUEST,
        ),
        (
            "unknown part",
            base().text("evil", "x").part("model", model("a.stl")),
            StatusCode::BAD_REQUEST,
        ),
        (
            "empty model",
            base().part("model", Part::bytes(Vec::new()).file_name("a.stl")),
            StatusCode::BAD_REQUEST,
        ),
        (
            "model too large",
            base().part(
                "model",
                Part::bytes(vec![b'x'; 1024 * 1024 + 1]).file_name("a.stl"),
            ),
            StatusCode::PAYLOAD_TOO_LARGE,
        ),
    ];
    for (what, form, status) in cases {
        let res = w.slice(form).await;
        assert_eq!(res.status(), status, "{what}");
        assert!(error(res).await["error"].is_string(), "{what}");
    }
    assert!(
        w.rec("args.txt").is_empty(),
        "the slicer must not run for a bad upload"
    );
    w.assert_work_dir_empty().await;
}

#[test]
fn fake_orca_is_executable() {
    use std::os::unix::fs::PermissionsExt;
    let mode = std::fs::metadata(Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fake-orca.sh"))
        .unwrap()
        .permissions()
        .mode();
    assert!(mode & 0o111 != 0, "chmod +x tests/fake-orca.sh");
}

fn fixture(name: &str) -> Vec<u8> {
    std::fs::read(manifest().join("tests/fixtures").join(name)).unwrap()
}

impl Worker {
    /// A slice (or scene) request for a model from the fixtures or by hand.
    fn project_form(&self, name: &str, model: Vec<u8>, options: Value) -> Form {
        Form::new()
            .text("machine", machine().to_string())
            .text("process", process().to_string())
            .text("filament", json!({"name": "PLA", "type": "filament"}).to_string())
            .text("options", options.to_string())
            .part("model", Part::bytes(model).file_name(name.to_string()))
    }
}

/// The scene's JSON header.
async fn scene(w: &Worker, name: &str, model: Vec<u8>) -> (Value, usize) {
    let form = Form::new()
        .text(
            "machine",
            json!({"name": "Small", "printable_area": ["0x0", "120x0", "120x120", "0x120"], "printable_height": "120"})
                .to_string(),
        )
        .part("model", Part::bytes(model).file_name(name.to_string()));
    let res = w.post("/v1/scene").multipart(form).send().await.unwrap();
    assert_eq!(res.status(), 200);
    let body = res.bytes().await.unwrap();
    let n = u32::from_le_bytes(body[..4].try_into().unwrap()) as usize;
    assert_eq!(n % 4, 0);
    (
        serde_json::from_slice(&body[4..4 + n]).unwrap(),
        body.len() - 4 - n,
    )
}

#[tokio::test]
async fn scenes_show_plates_fitted_to_the_machine() {
    let w = start().await;
    let (s, rest) = scene(&w, "x.3mf", fixture("plates.3mf")).await;
    assert_eq!(s["source"]["size"], json!([256.0, 256.0]));
    assert_eq!(s["items"].as_array().unwrap().len(), 4);
    let fits: Vec<&str> = s["plates"]
        .as_array()
        .unwrap()
        .iter()
        .map(|p| p["fit"]["how"].as_str().unwrap())
        .collect();
    assert_eq!(fits, ["arranged", "kept", "centred"]);
    // Four boxes: 8 points and 12 triangles each.
    assert_eq!(rest, 4 * (8 + 12) * 12);

    // Anything else is converted by Orca first.
    let (s, _) = scene(&w, "x.obj", w.model("ok")).await;
    assert_eq!(s["plates"][0]["fit"]["items"][0]["x"], json!(60.0));
    w.assert_work_dir_empty().await;

    let bad = Form::new()
        .text(
            "machine",
            json!({"name": "No bed", "printable_area": ["0x0"]}).to_string(),
        )
        .part("model", Part::bytes(fixture("plates.3mf")).file_name("x.3mf"));
    let res = w.post("/v1/scene").multipart(bad).send().await.unwrap();
    assert_eq!(res.status(), 422);
    assert_eq!(error(res).await["kind"], "profile");
}

#[tokio::test]
async fn projects_are_laid_out_before_slicing() {
    let w = start().await;
    let res = w
        .slice(w.project_form("x.3mf", fixture("plates.3mf"), json!({"plate": 2})))
        .await;
    assert_eq!(res.status(), 200);
    let gcode = res.text().await.unwrap();
    assert!(
        gcode.contains("--arrange 0") && gcode.contains("placed.3mf"),
        "{gcode}"
    );
    assert!(gcode.contains("--slice 2") && gcode.contains("--allow-newer-file"));

    let one = json!({"item": 0, "x": 50, "y": 60, "rot": [1, 0, 0, 0]});
    let res = w
        .slice(w.project_form("x.obj", w.model("ok"), json!({"placement": [one, one]})))
        .await;
    assert_eq!(res.status(), 200, "{}", res.text().await.unwrap());

    for (options, what) in [
        (json!({"plate": 4}), "no plate 4"),
        (
            json!({"placement": [{"item": 0, "x": 2, "y": 60, "rot": [1, 0, 0, 0]}]}),
            "bracket isn't fully on the build plate",
        ),
        (
            json!({"placement": [{"item": 9, "x": 50, "y": 60, "rot": [1, 0, 0, 0]}]}),
            "isn't in the model",
        ),
    ] {
        let res = w
            .slice(w.project_form("x.3mf", fixture("plates.3mf"), options))
            .await;
        assert_eq!(res.status(), 422, "{what}");
        let e = error(res).await;
        assert_eq!(e["kind"], "model");
        assert!(e["error"].as_str().unwrap().contains(what), "{e}");
    }
    for options in [
        json!({"placement": []}),
        json!({"placement": [one], "orient": true}),
        json!({"placement": [{"item": 0, "x": 1, "y": 1}]}),
    ] {
        let res = w
            .slice(w.project_form("x.3mf", fixture("plates.3mf"), options))
            .await;
        assert_eq!(res.status(), 400);
    }
    w.assert_work_dir_empty().await;
}

#[test]
fn fake_step_is_executable() {
    use std::os::unix::fs::PermissionsExt;
    let mode = std::fs::metadata(manifest().join("tests/fake-step.sh"))
        .unwrap()
        .permissions()
        .mode();
    assert!(mode & 0o111 != 0, "chmod +x tests/fake-step.sh");
}

#[tokio::test]
async fn step_files_are_converted_first() {
    let w = start().await;
    let step = |line: &str| format!("ISO-10303-21;\n{line}\n").into_bytes();
    let send = |name: &'static str, body: Vec<u8>, options: Value| {
        let w = &w;
        async move {
            let form = Form::new()
                .text("machine", machine().to_string())
                .text("process", process().to_string())
                .text("filament", json!({"name": "PLA"}).to_string())
                .text("options", options.to_string())
                .part("model", Part::bytes(body).file_name(name));
            w.slice(form).await
        }
    };
    let fake = String::from_utf8(w.model("ok")).unwrap();
    let res = send("part.STEP", step(fake.trim()), json!({"copies": 2})).await;
    assert_eq!(res.status(), 200);
    assert!(w.rec("args.txt").ends_with("--clone-objects\n2\n--mstpp\n60\n--slice\n1\n--outputdir\nout\n--debug\n3\n--logfile\norca.log\nmodel.stl\n"), "{}", w.rec("args.txt"));

    let one = json!({"item": 0, "x": 50, "y": 60, "rot": [1, 0, 0, 0]});
    let res = send("part.stp", step(""), json!({"placement": [one]})).await;
    assert_eq!(res.status(), 200);
    assert!(res.text().await.unwrap().contains("placed.3mf"));

    let form = Form::new()
        .text("machine", machine().to_string())
        .part("model", Part::bytes(step("")).file_name("part.step"));
    let res = w.post("/v1/scene").multipart(form).send().await.unwrap();
    assert_eq!(res.status(), 200);

    for (line, kind, says) in [
        (
            "/* FAKE bad */",
            "model",
            "there's no solid or surface in this STEP file",
        ),
        ("/* FAKE crash */", "crashed", "couldn't be converted"),
    ] {
        let res = send("part.step", step(line), json!({})).await;
        assert_eq!(res.status(), 422);
        let e = error(res).await;
        assert_eq!(e["kind"], kind, "{e}");
        assert!(e["error"].as_str().unwrap().contains(says), "{e}");
    }
    w.assert_work_dir_empty().await;

    let w = start_with(|c| c.timeout = Duration::from_millis(300)).await;
    let form = Form::new().text("machine", machine().to_string()).part(
        "model",
        Part::bytes(step("/* FAKE sleep */")).file_name("part.step"),
    );
    let res = w.post("/v1/scene").multipart(form).send().await.unwrap();
    assert_eq!(error(res).await["kind"], "timeout");
    w.assert_work_dir_empty().await;

    let w = start_with(|c| c.step = "/nonexistent/step2stl".into()).await;
    let form = Form::new()
        .text("machine", machine().to_string())
        .part("model", Part::bytes(step("")).file_name("part.step"));
    let res = w.post("/v1/scene").multipart(form).send().await.unwrap();
    assert_eq!(res.status(), 422);
    assert!(
        error(res).await["error"]
            .as_str()
            .unwrap()
            .contains("can't convert STEP")
    );
}

#[tokio::test]
async fn a_prime_tower_has_a_place() {
    let w = start().await;
    let send = |options: Value| {
        let mut machine = machine();
        machine["enable_prime_tower"] = json!("1");
        let form = Form::new()
            .text("machine", machine.to_string())
            .text("options", options.to_string())
            .part("model", Part::bytes(fixture("plates.3mf")).file_name("x.3mf"));
        w.slice(form)
    };
    let ab = json!([{"item": 0, "x": 50, "y": 60, "rot": [1, 0, 0, 0]},
                    {"item": 1, "x": 50, "y": 100, "rot": [1, 0, 0, 0]}]);
    for (options, says) in [
        (json!({"project_settings": true}), None),
        (
            json!({"project_settings": true, "placement": ab, "tower": [120, 120]}),
            None,
        ),
        (
            json!({"project_settings": true, "placement": ab, "tower": [45, 50]}),
            Some("the prime tower overlaps bracket"),
        ),
        (
            json!({"project_settings": true, "placement": ab, "tower": [190, 50]}),
            Some("isn't fully on the build plate"),
        ),
        (
            json!({"project_settings": true, "tower": [190, 50]}),
            Some("no usable position"),
        ),
    ] {
        let res = send(options.clone()).await;
        match says {
            None => assert_eq!(res.status(), 200, "{options}"),
            Some(s) => {
                assert!(!res.status().is_success(), "{options}");
                let e = error(res).await;
                assert!(e["error"].as_str().unwrap().contains(s), "{e}");
            }
        }
    }
}
