# Build data

[Русский](builds.ru.md) · [User guide](guide.md)

**Builds** reads BuildKit history through Docker Buildx. It uses the builder tied to the window’s Docker context. A separate builder selected in your shell may show different records.

**Active builds** shows progress. **Build history** lists finished runs across targets. Select a running build to open **Logs**, or a finished one to open **Info**. **History** inside a build compares runs of the same target.

## Check a record from the terminal

Use the same Docker context and builder as the app. Run the first command, then set `ID` to the last part of the `builder/node/id` reference. For the last command, set `DIGEST` to the provenance attachment digest for the platform you want.

```sh
docker buildx history ls --format json --no-trunc
docker buildx history inspect --format json -- "$ID"
docker buildx history logs --progress plain -- "$ID"
docker buildx history logs --progress rawjson -- "$ID"
docker buildx history inspect attachment -- "$ID" "$DIGEST"
```

ContainerViewer keeps the full reference. If two nodes report the same ID, the app disables inspection and deletion for those records. Only finished records in the main list qualify for bulk deletion.

## Info and Inspect

**Info** shows the target platform, revision, build arguments, dependencies and outputs when available. **Inspect** shows the underlying JSON. Review it before sharing. Even arguments hidden in **Info** can appear there in plain text.

- The list runs up to two metadata queries at a time. Only the selected, finished build triggers a [history export](https://docs.docker.com/reference/cli/docker/buildx/history/export/).
- The app reads the archive in memory, verifies the record ID and matches image tags to outputs by exporter index. The size of an OCI index measures the JSON file. Use **Images** to check image size.
- **Trace (exported)** describes the trace in the archive. Buildx can rewrite it during export, changing its size and digest. If export fails, basic inspection still works.

## Source and Error

`inspect` returns the Dockerfile path. **Source** shows the text saved at build time. ContainerViewer looks for the file in the selected platform’s [provenance attachment](https://docs.docker.com/reference/cli/docker/buildx/history/inspect/attachment/). If the archive lacks that attachment, it requests it by digest.

The app decodes `source.infos[].data` from Base64 in BuildKit metadata. It tries the full path first, then a unique filename. If the file is missing, **Source unavailable** appears. The app never substitutes a local copy that may have changed.

For multi-platform builds, dependencies come from the selected attestation’s `buildDefinition.resolvedDependencies` (SLSA v1) or `materials` (v0.2). For single-platform builds, `inspect` can also supply `Materials`.

On failure, **Error** replaces **Source**. It shows the error message and any excerpt or line number the builder saved.

## Logs and timing

**Stages** groups events by step digest and tracks transfers within each step. The list follows up to four active builds, plus the open build. As BuildKit discovers steps, the total can grow. Leaving **Builds** or switching contexts stops the readers.

**Plain text** shows [Buildx output](https://docs.docker.com/reference/cli/docker/buildx/history/logs/). Buildx writes progress to stderr even on success. Check the exit status when diagnosing a failure. Search and copy include collapsed steps.

| Metric | Meaning |
| --- | --- |
| Elapsed | Wall time from start to finish or now. |
| Step time | Sum of measured step durations. Overlapping steps can push it above elapsed time. It does not measure CPU use. |
| Parallel | Time with at least two overlapping steps, calculated from completed intervals. |
| Cached | Cache hits divided by the total step count. Skipped steps do not count as hits. |
| Build / Export | Export intervals count once, even when they overlap. Build covers the remaining time. Click a segment to find its longest measured step in Logs. |

For example, one build took 46.2 seconds with 14 of 23 steps cached. Export accounted for 45.1 seconds, including 32 seconds to export layers. Adding those 32 seconds again would double-count the transfer.

## History

ContainerViewer matches the builder, build name, repository, Dockerfile, target and platforms within a Docker context. If both records lack a repository, their build context paths must match and be nonempty. Revisions and worker nodes can differ.

The chart shows up to 30 runs including the selected one, oldest first. Bars show duration. The green strip below each bar shows the cache hit rate. The dashed line marks the median of known durations. The table lists newest first. Click a bar or row to select another run. Double-click a bar to open that build.

With at least 50 records in the main list, the app requests up to five older pages using `startedAt<…` and inspects up to 30 candidates with the same builder and name. If the builder ignores the filter or has discarded records, the comparison covers only the runs it found.

## Limits

| Data | Limit |
| --- | --- |
| Stages | 32 MiB of log text or 250,000 lines, 8 MiB per JSON event |
| Plain text | 32 MiB per stream, 250,000 displayed lines |
| Search | First 50,000 matches |
| History export | 32 MiB compressed, 64 MiB after gzip decompression, 1,024 tar entries |
