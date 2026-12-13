# Gateway model metadata and Codex version

1. Test inline metadata registration and metadata-only idle refresh in Pi. Move the six catalog fetches and last-good persisted snapshot to the gateway. Join by target with account suffix stripped; expose only client metadata, never upstream URL or headers. Remove Pi catalog fetch/cache.
2. Test Codex refresh against a mock GitHub stable-release endpoint and Codex catalog. Share last-known release across accounts; prefer GitHub, then its last known release, then environment, YAML and built-in default. Remove dashboard editing and ignore legacy override state. Keep effective version on /models.
3. Run Rust and Pi suites, lint, typecheck, and verify live public source shape. Deploy gateway before Pi extension. No prompt-cache expiration.
