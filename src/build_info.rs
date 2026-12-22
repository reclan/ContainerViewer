//! Map Buildx inspect data and independently arriving step measurements into the inspector.
use crate::{
    AppWindow, BuildField, BuildInfo, BuildLine, BuildSegment, View,
    docker::{build_details::BuildDetails, build_steps::BuildSteps},
    resources::{bytes, model, status_tone},
};
use chrono::{DateTime, Local};
use slint::{ComponentHandle, Model, ModelExt, ModelRc, SharedString, VecModel};

fn field(name: &str, note: &str, value: &str) -> BuildField {
    BuildField {
        name: name.into(),
        note: note.into(),
        value: value.into(),
    }
}

fn result_name(kind: &str) -> &str {
    match kind {
        "application/vnd.oci.image.index.v1+json" => "OCI image index",
        "application/vnd.oci.image.manifest.v1+json" => "OCI image manifest",
        "application/vnd.docker.distribution.manifest.list.v2+json" => "Docker manifest list",
        "application/vnd.docker.distribution.manifest.v2+json" => "Docker image manifest",
        "https://slsa.dev/provenance/v1" => "Provenance v1",
        "https://slsa.dev/provenance/v0.2" => "Provenance v0.2",
        "https://spdx.dev/Document" => "SPDX SBOM",
        _ => kind,
    }
}

fn seconds(time: Option<f64>) -> SharedString {
    match time {
        Some(t) if t > 0. && t < 0.01 => "<0.01s".into(),
        Some(t) if t >= 0. && t.is_finite() => format!("{t:.2}s").into(),
        _ => Default::default(),
    }
}

fn cache(hits: usize, total: usize) -> (SharedString, SharedString) {
    if total == 0 || hits > total {
        return Default::default();
    }
    (
        format!("{hits} / {total}").into(),
        format!("{:.1}%", 100. * hits as f64 / total as f64).into(),
    )
}

fn segments(build: &BuildSteps) -> Vec<BuildSegment> {
    let Some(elapsed) = build.elapsed.filter(|v| *v > 0. && v.is_finite()) else {
        return vec![];
    };
    if build.export.is_some_and(|export| export > elapsed) {
        return vec![];
    }
    // Export is a union of intervals. Link each aggregate to its longest
    // measured vertex, never to a nested transfer or a fabricated step.
    [(false, build.build), (true, build.export)]
        .into_iter()
        .filter_map(|(export, time)| {
            let time = time.filter(|t| *t > 0.)?;
            let step = build
                .steps
                .iter()
                .filter(|s| s.export == export && !s.skipped)
                .filter_map(|s| Some((s.duration?, s)))
                .max_by(|(a, _), (b, _)| a.total_cmp(b))
                .map(|(_, step)| step);
            let label = if export { "Export" } else { "Build" };
            let value = seconds(Some(time));
            let share = (time / elapsed).min(1.);
            let description = if export {
                "Export"
            } else {
                "Elapsed outside export"
            };
            let mut tip = format!("{description} · {value} · {:.1}%", 100. * share);
            if let Some(step) = step {
                tip.push_str(&format!("\nShow in Logs · {}", step.title));
            }
            Some(BuildSegment {
                label: label.into(),
                value,
                share: share as f32,
                step: step.map(|s| s.id.as_str()).unwrap_or_default().into(),
                tip: tip.into(),
                export,
            })
        })
        .collect()
}

pub fn timing(ui: &AppWindow, steps: &BuildSteps) {
    let info = ui.global::<BuildInfo>();
    info.set_step_elapsed(seconds(steps.elapsed));
    info.set_step_time(seconds(steps.step_time));
    info.set_parallel(seconds(steps.parallel));
    let (hits, share) = cache(steps.cached, steps.steps.len());
    info.set_step_cache(hits);
    info.set_step_share(share);
    info.set_progress(if steps.steps.is_empty() {
        Default::default()
    } else {
        format!(
            "{} of {} discovered steps complete",
            steps.completed,
            steps.steps.len()
        )
        .into()
    });
    info.set_segments(model(segments(steps)));
}

fn source_line(text: &str) -> BuildLine {
    let trimmed = text.trim_start();
    let word = trimmed.split_ascii_whitespace().next().unwrap_or_default();
    let keyword = match word.to_ascii_uppercase().as_str() {
        "ADD" | "ARG" | "CMD" | "COPY" | "ENTRYPOINT" | "ENV" | "EXPOSE" | "FROM"
        | "HEALTHCHECK" | "LABEL" | "MAINTAINER" | "ONBUILD" | "RUN" | "SHELL" | "STOPSIGNAL"
        | "USER" | "VOLUME" | "WORKDIR" => &text[..text.len() - trimmed.len() + word.len()],
        _ => "",
    };
    BuildLine {
        text: text.into(),
        keyword: keyword.into(),
        argument: word.eq_ignore_ascii_case("ARG") || word.eq_ignore_ascii_case("ENV"),
        comment: trimmed.starts_with('#'),
    }
}

// A Dockerfile can be much larger than the viewport. Share the exact source
// with Copy and only tokenize lines requested by the virtual list.
fn source_lines(text: SharedString) -> ModelRc<BuildLine> {
    let offsets = std::iter::once(0)
        .chain(text.match_indices('\n').map(|(i, _)| i + 1))
        .filter(|&i| i < text.len())
        .collect::<Vec<_>>();
    ModelRc::new(
        VecModel::from(offsets)
            .map(move |start| source_line(text[start..].lines().next().unwrap_or_default())),
    )
}

fn source(info: &BuildInfo<'_>, details: &BuildDetails) {
    let file = details.source.as_deref().filter(|s| !s.is_empty());
    let snippet = file.is_none() && !details.error_source.is_empty();
    let text = file.unwrap_or(&details.error_source);
    let text = SharedString::from(text);
    let lines = source_lines(text.clone());
    info.set_excerpt(if snippet {
        Default::default()
    } else {
        details.error_source.as_str().into()
    });
    // Error.Sources is already numbered and can start midway through a file.
    let error_row = if snippet {
        text.lines().position(|s| {
            s.split_once('|')
                .is_some_and(|(_, t)| t.trim_start().starts_with(">>>"))
        })
    } else {
        details
            .error_line
            .and_then(|n| n.checked_sub(1))
            .filter(|&i| i < lines.row_count())
    };
    info.set_error_row(error_row.map_or(-1, |i| i as i32));
    info.set_snippet(snippet);
    info.set_longest(
        text.lines()
            .max_by_key(|s| s.chars().count())
            .unwrap_or_default()
            .into(),
    );
    info.set_source(text);
    info.set_lines(lines);
}

pub fn show(ui: &AppWindow, details: &BuildDetails) {
    let info = ui.global::<BuildInfo>();
    let meta = &details.meta;
    info.set_notice(Default::default());
    info.set_warning(details.warning.as_str().into());
    info.set_builder(
        ui.global::<View>()
            .get_detail_key()
            .split_once('/')
            .map(|(builder, _)| builder.into())
            .unwrap_or_default(),
    );
    info.set_status(meta.status.as_str().into());
    info.set_tone(status_tone(&meta.status));
    info.set_error(details.error.as_str().into());
    info.set_platform(details.platform.as_str().into());
    info.set_platforms(model(
        meta.platforms.iter().map(|p| p.as_str().into()).collect(),
    ));
    info.set_started(
        DateTime::parse_from_rfc3339(&meta.started)
            .map(|t| {
                t.with_timezone(&Local)
                    .format("%b %-d · %H:%M")
                    .to_string()
                    .into()
            })
            .unwrap_or_default(),
    );
    info.set_record_elapsed(seconds(meta.duration_ns.map(|t| t as f64 / 1e9)));
    let (hits, share) = cache(meta.cached_steps, meta.total_steps);
    info.set_record_cache(hits);
    info.set_record_share(share);
    info.set_record_progress(if meta.total_steps > 0 {
        format!(
            "{} of {} steps complete",
            meta.completed_steps, meta.total_steps
        )
        .into()
    } else {
        "Build in progress".into()
    });
    info.set_dockerfile(meta.dockerfile.as_str().into());

    let mut origin = vec![field(
        if meta.repository.is_empty() {
            &meta.context
        } else {
            &meta.repository
        },
        "Revision",
        &meta.revision,
    )];
    if !meta.repository.is_empty() && !meta.context.is_empty() && meta.repository != meta.context {
        origin.push(field("Context", "", &meta.context));
    }
    if !meta.dockerfile.is_empty() || !meta.target.is_empty() {
        origin.push(field(&meta.dockerfile, "Target", &meta.target));
    }
    origin.extend(
        details
            .named_contexts
            .iter()
            .map(|(k, v)| field(k, "Context", v)),
    );
    info.set_origin(model(origin));
    info.set_dependencies(model(
        details
            .dependencies
            .iter()
            .map(|d| field(&d.kind, &d.platform, &d.digest))
            .collect(),
    ));

    // Don't put argument values in row data, tooltips, or the accessibility
    // tree. The inspector requests only the explicitly revealed argument.
    info.set_args(model(
        details
            .args
            .iter()
            .map(|(k, _)| SharedString::from(k.as_str()))
            .collect(),
    ));
    let values: Vec<_> = details
        .args
        .iter()
        .map(|(_, value)| value.clone())
        .collect();
    info.on_argument(move |index| {
        values
            .get(index as usize)
            .map(|v| v.as_str().into())
            .unwrap_or_default()
    });

    let config = details
        .config
        .iter()
        .map(|(k, v)| field(k, "", v))
        .chain(details.labels.iter().map(|(k, v)| field(k, "Label", v)));
    info.set_config(model(config.collect()));
    let artifacts = details.artifacts.iter().map(|a| {
        let mut name = result_name(&a.kind).to_owned();
        if !a.platform.is_empty() {
            name.push_str(" · ");
            name.push_str(&a.platform);
        }
        field(&name, &a.size.map(bytes).unwrap_or_default(), &a.digest)
    });
    info.set_results(model(
        artifacts
            .chain(
                details
                    .tags
                    .iter()
                    .map(|(tag, digest)| field(tag, "Tag", digest)),
            )
            .collect(),
    ));
    source(&info, details);
    info.set_revision(info.get_revision().wrapping_add(1));
}

pub fn clear(ui: &AppWindow) {
    // Release any previous secret values, historical source and jump targets
    // even if the next inspect fails or the user closes the inspector.
    show(ui, &BuildDetails::default());
    timing(ui, &BuildSteps::default());
    ui.global::<BuildInfo>()
        .set_notice("Loading build details…".into());
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::docker::build_steps::Step;

    #[test]
    fn source_preserves_line_numbers_indentation_and_non_ascii_text() {
        let rows = source_lines("# a\r\n\r\n  aRg ARGUMENT=世界\r\nRUN echo hello\n".into());
        assert_eq!(rows.row_count(), 4);
        assert!(rows.row_data(0).unwrap().comment);
        assert!(rows.row_data(1).unwrap().text.is_empty());
        let arg = rows.row_data(2).unwrap();
        assert_eq!(arg.text, "  aRg ARGUMENT=世界");
        assert_eq!(arg.keyword, "  aRg");
        assert!(arg.argument);
        assert_eq!(rows.row_data(3).unwrap().keyword, "RUN");
        assert_eq!(source_lines("".into()).row_count(), 0);
    }

    #[test]
    fn missing_measurements_stay_unknown() {
        assert!(cache(0, 0).0.is_empty());
        assert_eq!(cache(14, 23).1, "60.9%");
        assert_eq!(seconds(Some(0.)), "0.00s");
        assert!(seconds(None).is_empty());
        assert!(segments(&BuildSteps::default()).is_empty());
    }

    #[test]
    fn timing_jumps_to_the_longest_measured_vertex_in_each_group() {
        let step = |id: &str, duration, export, skipped| Step {
            id: id.into(),
            duration: Some(duration),
            export,
            skipped,
            ..Default::default()
        };
        let parts = segments(&BuildSteps {
            steps: vec![
                step("download", 0.1, false, false),
                step("compile", 1.0, false, false),
                step("unused", 3.0, false, true),
                step("publish", 9.0, true, false),
            ],
            elapsed: Some(10.),
            build: Some(1.),
            export: Some(9.),
            ..Default::default()
        });
        assert_eq!(parts[0].step, "compile");
        assert_eq!(parts[1].step, "publish");
        assert_eq!(parts[1].share, 0.9);
    }
}
