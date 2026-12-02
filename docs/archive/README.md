# Archived design documents

These documents describe the trusted server-container / local-AI add-on
execution design that was **never enabled**. The contract-only code that
implemented it (execution plans, OCI supervisor, runtime registry, evidence
scripts) was removed in Phase 0 of the add-on revamp (see `docs/ADDON_REVAMP.md`).
They are kept for history only and do not describe shipped behavior.
Compatibility routes under `/api/addons/trusted-service/*` still exist (see
`docs/ADDON_REVAMP.md`) but do not stage, approve or run anything.
