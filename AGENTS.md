# Senlun

- Monitoring only: no remote shells, command channels, or extra telemetry (GeoJS opt-out + manual region priority).
- Bound every cache, queue, buffer, and numeric config; fail closed on invalid input.
- Keep Service (`crates/senlun-service`) and Agent (`crates/senlun-agent`) decoupled and independently versioned.
- Do not run local builds; run `node scripts/repo-invariants.mjs` and `node --test scripts/*.test.mjs`. Obtain approval before adding deps, pushing, or releasing.
