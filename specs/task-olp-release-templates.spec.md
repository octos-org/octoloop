# Policy templates in packaged builds

- `test_crate_rejects_unexpected_files_or_substituted_source` in `scripts/test_release.py` accepts the complete pair of embedded policy templates at their pinned Git bytes. Reject partial bundles, additional programs, local settings, ordinary nested manifests and substituted bytes. A legacy package containing neither template remains verifiable.
