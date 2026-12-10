//! Archives: packing the selection, extracting, the jobs and their progress.

use super::*;
use crate::extract_conflicts::Decisions;

impl Platzwart {
    pub(super) fn open_archive_dialog(&mut self, targets: &[NodeId], window: &mut Window, cx: &mut Context<Self>) {
        let Some(tree) = self.tree.clone() else { return };
        let (entries, total): (Vec<PathBuf>, u64) = {
            let tree = tree.borrow();
            let entries = targets.iter().filter(|&&n| tree.node(n).parent != tree.root()).map(|&n| tree.path(n)).collect();
            (entries, targets.iter().map(|&n| tree.node(n).size).sum())
        };
        if entries.is_empty() {
            return;
        }
        let exclusions = self.exclusions.as_deref().cloned().unwrap_or_default();
        let nodes: Vec<NodeId> = targets.to_vec();
        let form = cx.new(|cx| ArchiveForm::new(entries, total, &exclusions, tree.clone(), nodes, window, cx));
        let weak = cx.entity().downgrade();
        // With something missing or wrong the dialog stays and says what.
        let compress = {
            let form = form.clone();
            move |window: &mut Window, cx: &mut App| match form.read(cx).spec(cx) {
                Ok((spec, exclusions, encryption)) => {
                    weak.update(cx, |this, cx| this.start_archive(spec, exclusions, encryption, cx)).ok();
                    window.close_dialog(cx);
                }
                Err(err) => form.update(cx, |f, cx| f.set_error(err, cx)),
            }
        };
        let choices = Choices::beside_input(vec![Choice::cancel(tr!("Cancel")), Choice::checked(tr!("Compress"), Kind::Plain, compress)], 1, cx);
        window.open_dialog(cx, move |dialog, window, cx| {
            dialog.title(tr!("Compress to archive")).w(px(620.)).child(form.clone()).choices(&choices, window, cx)
        });
    }

    pub(super) fn start_archive(
        &mut self,
        spec: ArchiveSpec,
        exclusions: Exclusions,
        encryption: Option<platzwart_archive::gpg::Encryption>,
        cx: &mut Context<Self>,
    ) {
        let progress = Arc::new(ArchiveProgress::new());
        let output = spec.output.clone();
        let work = cx.background_executor().spawn({
            let (progress, output) = (progress.clone(), output.clone());
            async move {
                let encryption = encryption.zip(crate::crypto::gpg());
                let (result, sealed) = archive_dialog::pack(&spec, exclusions, encryption, &progress);
                // Whether the archive is there to be selected: looked at here.
                let made = match &sealed {
                    Some(Ok(sealed)) => sealed.clone(),
                    _ => output,
                };
                let there = std::fs::symlink_metadata(&made).is_ok();
                (result, sealed, there)
            }
        });
        let task = cx.spawn({
            let output = output.clone();
            async move |this, cx| {
                let (result, sealed, there) = work.await;
                this.update(cx, |this, cx| this.finish_archive(&output, result, sealed, there, cx)).ok();
            }
        });
        self.archive_jobs.push(ArchiveJob { output, extracting: None, progress, _task: task });
        cx.notify();
    }

    /// Unpacks the archives among `targets` next to them, or each into a new
    /// folder named after it (with a free name).
    pub(super) fn extract_archives(&mut self, targets: &[NodeId], into_folder: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some(tree) = self.tree.clone() else { return };
        let archives: Vec<PathBuf> = targets
            .iter()
            .map(|&n| tree.borrow().path(n))
            .filter(|p| platzwart_archive::ExtractKind::of(p).is_some())
            .collect();
        self.extract_into(archives, None, into_folder, window, cx);
    }

    /// Unpacks `archives` into the folder `dest` – without one, each into
    /// the folder it is in –: right there, or (`into_folder`) each into a
    /// new folder named after it (a free name). Where each goes is found on
    /// a thread: it looks at the disk. Right there, files of the archives
    /// may be in the way of files that are there: then a dialog asks first
    /// what to do with them (see `extract_conflicts`).
    pub(super) fn extract_into(
        &mut self,
        archives: Vec<PathBuf>,
        dest: Option<PathBuf>,
        into_folder: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if archives.is_empty() {
            return;
        }
        let work = cx.background_executor().spawn(async move {
            let plan = extract_plan(archives, dest.as_deref(), into_folder);
            // A folder of its own is a new one: nothing in the way there.
            let conflicts: Vec<(PathBuf, platzwart_archive::Conflict)> = if into_folder {
                Vec::new()
            } else {
                plan.iter()
                    .flat_map(|(archive, dest)| {
                        let found = platzwart_archive::conflicts(archive, dest).unwrap_or_default();
                        found.into_iter().map(|conflict| (archive.clone(), conflict))
                    })
                    .collect()
            };
            (plan, conflicts)
        });
        cx.spawn_in(window, async move |this, cx| {
            let (plan, conflicts) = work.await;
            this.update_in(cx, |this, window, cx| {
                if conflicts.is_empty() {
                    return this.start_extracts(plan, into_folder, Decisions::default(), cx);
                }
                let weak = cx.entity().downgrade();
                crate::extract_conflicts::ask(&conflicts, window, cx, move |decisions, _, cx| {
                    let plan = plan.clone();
                    weak.update(cx, |this, cx| this.start_extracts(plan, into_folder, decisions, cx)).ok();
                });
            })
            .ok();
        })
        .detach();
    }

    /// Extracts each archive into its folder, a job each (see
    /// `extract_plan`); files in the way as `decisions` say – skipped where
    /// they say nothing.
    fn start_extracts(&mut self, plan: Vec<(PathBuf, PathBuf)>, into_folder: bool, decisions: Decisions, cx: &mut Context<Self>) {
        let decisions = Arc::new(decisions);
        for (archive, dest) in plan {
            let progress = Arc::new(ArchiveProgress::new());
            let work = cx.background_executor().spawn({
                let (progress, archive, dest, decisions) = (progress.clone(), archive.clone(), dest.clone(), decisions.clone());
                async move {
                    let choose = |target: &std::path::Path| {
                        decisions.get(&(archive.clone(), target.to_path_buf())).copied().unwrap_or(platzwart_archive::OnConflict::Skip)
                    };
                    platzwart_archive::extract_choosing(&archive, &dest, &progress, &choose)
                }
            });
            let task = cx.spawn({
                let (archive, dest) = (archive.clone(), dest.clone());
                async move |this, cx| {
                    let result = work.await;
                    this.update(cx, |this, cx| this.finish_extract(&archive, &dest, into_folder, result, cx)).ok();
                }
            });
            self.archive_jobs.push(ArchiveJob { output: dest, extracting: Some(archive), progress, _task: task });
        }
        cx.notify();
    }

    pub(super) fn finish_extract(
        &mut self,
        archive: &std::path::Path,
        dest: &std::path::Path,
        into_folder: bool,
        result: Result<platzwart_archive::Extracted, Box<platzwart_archive::Stopped>>,
        cx: &mut Context<Self>,
    ) {
        self.archive_jobs.retain(|job| job.extracting.as_deref() != Some(archive));
        let name = archive.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        // Done or stopped: what it made can be undone – also what stays of
        // an extraction cancelled or failed.
        let created = match &result {
            Ok(done) => &done.created,
            Err(stopped) => &stopped.done.created,
        };
        if !created.is_empty() {
            self.history.push(tr!("Extract {name}", name = name), undo::Entry::Created(created.clone()));
        }
        // What it made comes into the list of the folder it went into,
        // selected – extracted into a folder of its own, that folder.
        let parent = if into_folder { dest.parent() } else { Some(dest) };
        // What was replaced changed: it is selected too, its folder read again.
        let replaced = match &result {
            Ok(done) => &done.replaced,
            Err(stopped) => &stopped.done.replaced,
        };
        let changed: Vec<PathBuf> = created.iter().chain(replaced).cloned().collect();
        let change = parent.map(|dir| crate::own_change::created(dir, &changed));
        self.message = Some(match result {
            Ok(done) => {
                let mut text = trn!(
                    done.files,
                    "{name} extracted: {n} file, {size}",
                    "{name} extracted: {n} files, {size}",
                    name = name,
                    size = format::bytes(done.bytes)
                );
                if !done.replaced.is_empty() {
                    text.push_str(" · ");
                    text.push_str(&trn!(done.replaced.len(), "{n} file replaced", "{n} files replaced"));
                }
                if !done.skipped.is_empty() {
                    text.push_str(" · ");
                    text.push_str(&trn!(
                        done.skipped.len(),
                        "{n} skipped (exists already, link or unsafe path)",
                        "{n} skipped (exist already, links or unsafe paths)"
                    ));
                }
                text
            }
            Err(stopped) => {
                let mut text = match stopped.error {
                    platzwart_archive::ArchiveError::Cancelled => tr!("{name}: cancelled", name = name),
                    err => format!("{name}: {err}"),
                };
                if stopped.done.files > 0 {
                    text.push_str(" · ");
                    text.push_str(&trn!(
                        stopped.done.files,
                        "{n} file stays (Ctrl+Z removes it)",
                        "{n} files stay (Ctrl+Z removes them)"
                    ));
                }
                text
            }
        }
        .into());
        if let Some(change) = change {
            self.show_change(change, cx);
        }
        cx.notify();
    }

    /// `there`: the archive made is there (looked at on the thread).
    pub(super) fn finish_archive(
        &mut self,
        output: &std::path::Path,
        result: Result<platzwart_archive::Summary, platzwart_archive::ArchiveError>,
        sealed: Option<Result<PathBuf, String>>,
        there: bool,
        cx: &mut Context<Self>,
    ) {
        self.archive_jobs.retain(|job| job.output != output);
        let name = match &sealed {
            Some(Ok(sealed)) => sealed.file_name(),
            _ => output.file_name(),
        }
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
        self.message = Some(match result {
            Ok(summary) => {
                let mut text = trn!(
                    summary.files,
                    "{name} created: {n} file, {size_in} → {size_out}",
                    "{name} created: {n} files, {size_in} → {size_out}",
                    name = name,
                    size_in = format::bytes(summary.bytes_in),
                    size_out = format::bytes(summary.bytes_out)
                );
                if !summary.skipped.is_empty() {
                    text.push_str(" · ");
                    text.push_str(&trn!(summary.skipped.len(), "{n} skipped", "{n} skipped"));
                }
                match &sealed {
                    Some(Ok(_)) => {
                        text.push_str(" · ");
                        text.push_str(tr!("encrypted"));
                    }
                    Some(Err(err)) => {
                        text.push_str(" · ");
                        text.push_str(&tr!("not encrypted: {error}", error = err));
                    }
                    None => {}
                }
                text
            }
            Err(platzwart_archive::ArchiveError::Cancelled) => tr!("{name}: cancelled", name = name),
            Err(err) => format!("{name}: {err}"),
        }
        .into());
        // The new archive comes into its folder's list, selected.
        let made = match sealed {
            Some(Ok(sealed)) => sealed,
            _ => output.to_path_buf(),
        };
        let dirs = output.parent().map(std::path::Path::to_path_buf).into_iter().collect();
        let select = if there { vec![made] } else { Vec::new() };
        self.show_change(OwnChange { dirs, select, ..OwnChange::default() }, cx);
        cx.notify();
    }

    /// Asks for the password (of the file, or of the secret key it is for)
    /// and decrypts the file next to it.
    pub(super) fn decrypt(&mut self, sealed: PathBuf, window: &mut Window, cx: &mut Context<Self>) {
        let Some(gpg) = crate::crypto::gpg() else { return };
        let name = sealed.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        let weak = cx.entity().downgrade();
        crate::crypto::ask_password(
            tr!("Decrypt {name}", name = name),
            tr!("The password the file was encrypted with – or the one of your key it is for.").to_string(),
            window,
            cx,
            Rc::new(move |password, _, cx| {
                let sealed = sealed.clone();
                weak.update(cx, |this, cx| {
                    let plain = crate::crypto::decrypted_path(&sealed);
                    let work = cx.background_executor().spawn({
                        let (sealed, plain) = (sealed.clone(), plain.clone());
                        async move {
                            let result = gpg.decrypt(&sealed, &plain, &password);
                            // What was written of it goes again.
                            if result.is_err() {
                                let _ = std::fs::remove_file(&plain);
                            }
                            result
                        }
                    });
                    this.message = Some(tr!("Decrypting …").into());
                    cx.spawn(async move |this, cx| {
                        let result = work.await;
                        this.update(cx, |this, cx| {
                            let shown = plain.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                            let decrypted = result.is_ok();
                            this.message = Some(match result {
                                Ok(()) => tr!("Decrypted: {name}", name = shown),
                                Err(err) => tr!("Not decrypted: {error}", error = err),
                            }
                            .into());
                            // The decrypted file comes into its folder's list, selected.
                            let dirs = plain.parent().map(std::path::Path::to_path_buf).into_iter().collect();
                            let select = if decrypted { vec![plain.clone()] } else { Vec::new() };
                            this.show_change(OwnChange { dirs, select, ..OwnChange::default() }, cx);
                            cx.notify();
                        })
                        .ok();
                    })
                    .detach();
                    cx.notify();
                })
                .ok();
            }),
        );
    }

    pub(super) fn cancel_archives(&mut self, cx: &mut Context<Self>) {
        for job in &self.archive_jobs {
            job.progress.cancel();
        }
        cx.notify();
    }
}

/// Where each of `archives` is extracted: into `dest` (without one, the
/// folder it is in) – or, `into_folder`, into a new folder there named
/// after it, a name neither on disk nor chosen for one of the others
/// ("Fotos", "Fotos (2)" …). Looks at the disk: for a thread.
pub(super) fn extract_plan(archives: Vec<PathBuf>, dest: Option<&std::path::Path>, into_folder: bool) -> Vec<(PathBuf, PathBuf)> {
    let mut chosen: Vec<PathBuf> = Vec::new();
    archives
        .into_iter()
        .filter_map(|archive| {
            let dir = dest.map(std::path::Path::to_path_buf).or_else(|| archive.parent().map(PathBuf::from))?;
            if !into_folder {
                return Some((archive, dir));
            }
            let name = platzwart_archive::ExtractKind::stem(&archive);
            let folder = std::iter::once(dir.join(&name))
                .chain((2..).map(|n| dir.join(format!("{name} ({n})"))))
                .find(|folder| !chosen.contains(folder) && std::fs::symlink_metadata(folder).is_err())?;
            chosen.push(folder.clone());
            Some((archive, folder))
        })
        .collect()
}
