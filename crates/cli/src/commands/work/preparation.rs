use super::*;

fn hash_archive_tree(root: &Path) -> io::Result<ContentHash> {
    fn visit(dir: &Path, root: &Path, entries: &mut Vec<(String, PathBuf)>) -> io::Result<()> {
        let mut children = fs::read_dir(dir)?.collect::<Result<Vec<_>, _>>()?;
        children.sort_by_key(|entry| entry.file_name());
        for child in children {
            let path = child.path();
            let meta = fs::symlink_metadata(&path)?;
            if meta.file_type().is_symlink() {
                return Err(invalid("analysis archive must not contain symlinks"));
            }
            if meta.is_dir() {
                visit(&path, root, entries)?;
            } else if meta.is_file() {
                let relative = path
                    .strip_prefix(root)
                    .or_invalid()?
                    .to_str()
                    .ok_or_else(|| invalid("analysis archive path is not UTF-8"))?
                    .replace('\\', "/");
                entries.push((relative, path));
            }
        }
        Ok(())
    }
    let mut entries = Vec::new();
    visit(root, root, &mut entries)?;
    let mut bytes = Vec::new();
    for (relative, path) in entries {
        bytes.extend_from_slice(&(relative.len() as u32).to_le_bytes());
        bytes.extend_from_slice(relative.as_bytes());
        bytes.extend_from_slice(&fs::read(&path)?);
    }
    Ok(ContentHash::of(&bytes))
}

impl Runner<'_> {
    pub(super) fn prepared(&self, track: &Track) -> io::Result<Arc<PreparedTrack>> {
        let _stage = otohane_render::build_timing::start(
            otohane_render::build_timing::TimingStage::PrepareTrack,
        );
        let select = || self.settings.preparation_policy(self.work, track);
        let verify = |prepared: &PreparedTrack, policy: &PreparationPolicy| {
            prepared.verify_reusable_inputs(
                self.work,
                track,
                &policy.profile,
                policy.catalog.as_deref(),
            )
        };
        let recheck = |prepared: &PreparedTrack, previous: &PreparationPolicy, changed| {
            let policy = match select() {
                Ok(policy) => policy,
                Err(error) => {
                    if matches!(
                        error.kind(),
                        io::ErrorKind::NotFound | io::ErrorKind::InvalidData
                    ) {
                        verify(prepared, previous)?;
                    }
                    return Err(error);
                }
            };
            if !previous.same_as(&policy) {
                let role = if previous.catalog != policy.catalog {
                    "SE catalog"
                } else {
                    "editing profile or synchronization"
                };
                return Err(invalid(format!("{changed}: {role}")));
            }
            verify(prepared, &policy)?;
            Ok(policy)
        };
        let cached = match self.prepared.get_ready(&track.project_id) {
            Some(cached) => cached,
            None => self
                .prepared
                .get_or_try_init(track.project_id.clone(), || {
                    let policy = select()?;
                    let track = Arc::new(self.settings.prepare_with_context(
                        self.work,
                        track,
                        &policy,
                        &self.preparation,
                    )?);
                    Ok::<_, io::Error>(PreparedEntry { track, policy })
                })?,
        };
        recheck(
            &cached.track,
            &cached.policy,
            "cached preparation policy changed",
        )?;
        self.preparation
            .verify_track_audio(track, &cached.track.snapshot)?;
        self.preparation.verify_se_assets(&cached.track)?;
        Ok(Arc::clone(&cached.track))
    }

    pub(super) fn checked_edit(
        &self,
        prepared: &PreparedTrack,
        track: &Track,
        archive_root: &Path,
        analysis_id: ContentHash,
        paths: edit::EditPaths<'_>,
    ) -> Result<Arc<edit::CheckedEdit>, VoicePassError> {
        let cache_key = || -> io::Result<EditCheckKey> {
            let ledger = hash_path(paths.ledger)?;
            let catalog = hash_path(
                paths
                    .catalog
                    .ok_or_else(|| invalid("edit.v3 requires map.json"))?,
            )?;
            let decisions_path = self.work.decisions_path(&track.name);
            let decisions = match hash_path(&decisions_path) {
                Ok(hash) => Some(hash),
                Err(error) if error.kind() == io::ErrorKind::NotFound => None,
                Err(error) => return Err(error),
            };
            Ok(EditCheckKey {
                track: track.name.clone(),
                snapshot: prepared.snapshot.identity(),
                analysis: analysis_id,
                archive: hash_archive_tree(&archive_root.join(analysis_id.to_hex()))?,
                ledger,
                drop_heard: paths
                    .drop_heard
                    .map(pass::facts::verified_bytes)
                    .transpose()?
                    .map(ContentHash::of),
                catalog,
                decisions,
            })
        };
        let key = cache_key()?;
        let mut computed = false;
        let checked = self.checked_edits.get_or_try_init(key.clone(), || {
            computed = true;
            EDIT_CHECK_COMPUTATIONS.fetch_add(1, Ordering::Relaxed);
            let track_decisions = self.work.load_track_decisions(&track.name)?;
            edit::check(
                prepared,
                track,
                archive_root,
                analysis_id,
                paths,
                track_decisions.as_ref(),
                self.args.draft,
            )
        })?;
        if !computed {
            EDIT_CHECK_CACHE_HITS.fetch_add(1, Ordering::Relaxed);
        }
        if cache_key()? != key {
            return Err(invalid("edit check inputs changed during validation").into());
        }
        Ok(checked)
    }

    pub(super) fn requested_edit(
        &self,
        prepared: &PreparedTrack,
        track: &Track,
        paths: edit::EditPaths<'_>,
    ) -> Result<(state::Archive, Arc<edit::CheckedEdit>), VoicePassError> {
        let archive = self.edit_analysis(track, paths)?;
        let checked = self.checked_edit(prepared, track, &archive.root, archive.id, paths)?;
        Ok((archive, checked))
    }
}
