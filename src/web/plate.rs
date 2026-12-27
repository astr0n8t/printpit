//! The plate editor (PLAN §15.14): a job's model on its printer's bed, to move, turn and pick what
//! gets printed, and which plate of a 3MF. The page itself makes no worker call; the browser asks for
//! the scene when the editor opens (`static/js/plate.js`), and the worker reads the model.

use askama::Template;
use axum::Form;
use axum::extract::{Path, State};
use axum::http::{HeaderValue, header};
use axum::response::{IntoResponse, Response};
use serde::Deserialize;
use sha2::{Digest, Sha256};

use crate::auth::{ClientIp, CurrentUser, Operator, RequireRole};
use crate::db::printers;
use crate::db::slicer::{self as store, Job, JobStatus};
use crate::error::AppError;
use crate::moonraker::files;
use crate::slicer::options::{self, PLATES, SliceOptions};
use crate::slicer::queue;
use crate::slicer::{Profile, SlicerError, storage};
use crate::state::AppState;
use crate::web::layout::{HxRequest, Tab, page};
use crate::web::slice::{job_for, may_start, on_printer, record, tab_page};
use crate::web::slicer::slicing;

#[derive(Template)]
#[template(path = "tabs/plate.html")]
struct PlateTemplate {
    id: i64,
    model: String,
    printer: String,
    machine: String,
    /// Where the editor starts, for its script.
    plate: u32,
    placement: String,
    tower: String,
    /// Keeps the project's filaments, so there may be a prime tower.
    filaments: bool,
    copies: u32,
    arrange: bool,
    script: String,
    start_print: bool,
    /// Set for a draft, whose G-code hasn't been on the printer yet: whether "replace" is ticked.
    replace: Option<bool>,
    notice: Option<String>,
    error: Option<String>,
}

/// Why a job can't be laid out (again), if it can't.
fn refusal(state: &AppState, job: &Job, opts: &SliceOptions) -> Result<Option<&'static str>, AppError> {
    let kept = storage::model_extension(&job.model_name)
        .and_then(|ext| slicing(state).ok()?.storage.model_path(job.id, &ext))
        .is_some_and(|p| p.exists());
    Ok(if opts.calibration.is_some() {
        Some("A calibration print's layout is fixed.")
    } else if job.status().is_active() {
        Some("This job is already waiting or running.")
    } else if !kept {
        Some("The model is gone (removed after the retention period). Upload it again.")
    } else {
        None
    })
}

pub async fn show(
    State(state): State<AppState>,
    hx: HxRequest,
    user: RequireRole<Operator>,
    Path(id): Path<i64>,
) -> Result<Response, AppError> {
    let job = job_for(&state, id).await?;
    editor(&state, hx, &user, &job, None, None).await
}

pub(crate) async fn editor(
    state: &AppState,
    hx: HxRequest,
    user: &CurrentUser,
    job: &Job,
    notice: Option<String>,
    error: Option<String>,
) -> Result<Response, AppError> {
    let opts = SliceOptions::from_json(&job.options_json);
    if let Some(why) = refusal(state, job, &opts)? {
        let why = Some(why.to_string());
        return tab_page(state, hx, user, job.printer_id, Some(job.id), None, why).await;
    }
    let printer = match job.printer_id {
        Some(pid) => printers::get(&state.db, pid).await?.map(|p| p.name),
        None => None,
    };
    let machine = match job.machine_profile_id {
        Some(m) => store::get_profile(&state.db, m).await?.map(|p| p.info.name),
        None => None,
    };
    let html = PlateTemplate {
        id: job.id,
        model: job.model_name.clone(),
        printer: printer.unwrap_or_else(|| "a deleted printer".into()),
        machine: machine.unwrap_or_else(|| "a deleted profile".into()),
        plate: opts.plate,
        placement: opts
            .placement
            .as_ref()
            .and_then(|p| serde_json::to_string(p).ok())
            .unwrap_or_default(),
        tower: opts.tower.map(|[x, y]| format!("[{x},{y}]")).unwrap_or_default(),
        filaments: opts.project_settings,
        copies: opts.copies.unwrap_or(1),
        arrange: opts.arrange,
        script: crate::web::assets::url("js/plate.js"),
        start_print: job.start_print && job.status() == JobStatus::Draft,
        replace: (job.status() == JobStatus::Draft).then_some(opts.replace),
        notice,
        error,
    }
    .render()?;
    page(hx, user, Tab::Slice, html)
}

/// Names what a stored scene depends on besides the model: the machine (its bed, and what decides
/// the prime tower), and the scene's format, to be raised when `plate.js` needs something new in it.
fn scene_key(machine: &Profile) -> String {
    const FORMAT: &[u8] = b"2";
    let mut h = Sha256::new();
    h.update(FORMAT);
    h.update(serde_json::to_vec(machine).unwrap_or_default());
    hex::encode(&h.finalize()[..8])
}

/// What the editor draws. Errors are plain text, for the editor to show in place.
pub async fn scene(
    State(state): State<AppState>,
    _user: RequireRole<Operator>,
    Path(id): Path<i64>,
) -> Result<Response, AppError> {
    let job = job_for(&state, id).await?;
    let s = slicing(&state)?;
    let opts = SliceOptions::from_json(&job.options_json);
    let say = |status: axum::http::StatusCode, m: String| (status, m).into_response();
    if let Some(why) = refusal(&state, &job, &opts)? {
        return Ok(say(axum::http::StatusCode::CONFLICT, why.into()));
    }
    let machine = match job.machine_profile_id {
        Some(m) => store::get_profile(&state.db, m).await?,
        None => None,
    };
    let (Some(machine), Some(model)) = (
        machine,
        storage::model_extension(&job.model_name).and_then(|ext| s.storage.model_path(id, &ext)),
    ) else {
        return Ok(say(
            axum::http::StatusCode::CONFLICT,
            "This job's machine profile was deleted.".into(),
        ));
    };
    let key = scene_key(&machine.settings);
    let bytes = match tokio::fs::read(s.storage.scene_path(id, &key)).await {
        Ok(b) => b,
        Err(_) => match s.client.scene(&machine.settings, &model).await {
            Ok(b) => {
                if let Err(e) = s.storage.save_scene(id, &key, &b).await {
                    tracing::warn!(error = %e, job = id, "couldn't keep a plate editor scene");
                }
                b
            }
            Err(e) => {
                let detail = match &e {
                    SlicerError::Busy { .. } => {
                        "The slicer is opening another model. Try again in a moment.".into()
                    }
                    SlicerError::NotFound(_) => {
                        "This slicer worker is too old for the plate editor; update its image.".into()
                    }
                    e => format!("{} ({})", e.detail(), e.label()),
                };
                return Ok(say(axum::http::StatusCode::BAD_GATEWAY, detail));
            }
        },
    };
    let headers = [
        (
            header::CONTENT_TYPE,
            HeaderValue::from_static("application/octet-stream"),
        ),
        (header::CACHE_CONTROL, HeaderValue::from_static("no-store")),
    ];
    Ok((headers, bytes).into_response())
}

#[derive(Deserialize)]
pub struct LayoutForm {
    #[serde(default)]
    plate: String,
    #[serde(default)]
    placement: String,
    #[serde(default)]
    tower: String,
    start_print: Option<String>,
    replace: Option<String>,
}

/// Slices the job as laid out.
pub async fn slice(
    State(state): State<AppState>,
    hx: HxRequest,
    ip: ClientIp,
    user: RequireRole<Operator>,
    Path(id): Path<i64>,
    Form(f): Form<LayoutForm>,
) -> Result<Response, AppError> {
    let mut job = job_for(&state, id).await?;
    let s = slicing(&state)?;
    let mut opts = SliceOptions::from_json(&job.options_json);
    if refusal(&state, &job, &opts)?.is_some() {
        return editor(&state, hx, &user, &job, None, None).await;
    }
    let is_3mf = job.model_name.to_ascii_lowercase().ends_with(".3mf");
    let plate = match f.plate.trim().parse::<u32>() {
        Ok(p) if is_3mf && (1..=PLATES).contains(&p) => p,
        _ => 1,
    };
    let layout = options::parse_placement(&f.placement)
        .and_then(|placed| Ok((placed, options::parse_tower(&f.tower)?)));
    let (placed, tower) = match layout {
        Ok(l) => l,
        Err(e) => return editor(&state, hx, &user, &job, None, Some(e)).await,
    };
    let count = placed.len();
    opts.lay_out(plate, placed, tower);

    // The file may have appeared since the model was uploaded.
    opts.replace = f.replace.is_some();
    let printer = match job.printer_id {
        Some(pid) => printers::get(&state.db, pid).await?,
        None => None,
    };
    if job.status() == JobStatus::Draft
        && !opts.replace
        && let (Some(p), Some(name)) = (&printer, &opts.output)
    {
        let dir = opts.output_dir.as_deref().unwrap_or(queue::DEFAULT_OUTPUT_DIR);
        if on_printer(&state, p, dir, name).await {
            let e = format!(
                "{} is already on {}. Tick \"replace\", or upload the model again with another name.",
                files::join(dir, name),
                p.name
            );
            // Keeps the layout on the page.
            job.options_json = opts.to_json();
            job.start_print = f.start_print.is_some();
            return editor(&state, hx, &user, &job, None, Some(e)).await;
        }
    }

    let mut notice = format!("Queued {}.", job.model_name);
    let mut start_print = false;
    if f.start_print.is_some()
        && let Some(printer) = &printer
    {
        let note;
        (start_print, note) = may_start(&state, printer).await;
        if let Some(n) = note {
            notice.push(' ');
            notice.push_str(&n);
        }
    }
    if !store::retry(&state.db, id, &opts.to_json(), start_print).await? {
        let e = Some("This job is already waiting or running.".to_string());
        return tab_page(&state, hx, &user, job.printer_id, Some(id), None, e).await;
    }
    s.queue.wake();
    record(
        &state,
        ip,
        &user,
        job.printer_id,
        "slice_job_create",
        format!("job={id} layout objects={count} plate={plate} start_print={start_print}"),
    )
    .await;
    let res = tab_page(&state, hx, &user, job.printer_id, Some(id), Some(notice), None).await?;
    Ok(push_url(res, &format!("/slice/jobs/{id}")))
}

/// Has htmx show `url` in the address bar.
pub(crate) fn push_url(mut res: Response, url: &str) -> Response {
    if let Ok(v) = HeaderValue::from_str(url) {
        res.headers_mut().insert("hx-push-url", v);
    }
    res
}
