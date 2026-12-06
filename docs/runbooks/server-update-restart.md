# How the server restarts itself after an in-app update

## Problem
`POST /api/version/update/apply` (and the rollback and backup restore) swaps the binary and static files, then has
to restart the service. The unit is hardened (`User=board`, `NoNewPrivileges=yes`, empty capability set), so
`sudo -n systemctl restart screentra-cast-server` can never succeed from inside it: before rc.3 the request returned
HTTP 500 ("update applied but … restart failed") and the old binary kept serving.

## Options considered
| Option | Verdict |
| --- | --- |
| Server exits, systemd `Restart=` starts the new binary | **Chosen.** No privilege, no new unit, works with the unit every installed server already has. |
| Root path/oneshot unit triggered by a file the server writes | Needs a new root-owned unit on every server. The update tarball and the running server cannot install one (no root); only the install script can, so servers coming from rc.1/rc.2 would not have it. |
| polkit rule | Works only with `NoNewPrivileges` relaxed or a different restart route; adds a trust rule per host. |
| Dropping `NoNewPrivileges` and keeping sudo | Weakens the hardening the unit was written for. |

## How it works
1. After the swap, `restart_service` asks systemd (`systemctl show -p MainPID -p Restart -p RestartForceExitStatus`,
   unprivileged) whether *this* process is the unit's main process and whether systemd restarts it after exit
   status 75: `Restart=on-failure` or `always`, or `RestartForceExitStatus=75`.
2. If so it schedules `exit(75)` 2.5 seconds later, so the HTTP 200 for the update is flushed, and returns success.
   systemd restarts the unit after `RestartSec=5s`, now running the new binary.
3. If not (a dev run, a unit without a restart policy, systemd not answering) it falls back to the old
   `sudo -n systemctl restart`, so nothing that worked before stops working and an unsupervised server is never
   killed. User services (`systemctl --user`) keep using `systemctl --user restart`.
4. The System page shows the reconnect state, polls `/api/version` until it answers from a new process (new release
   tag/commit or a reset uptime), then reloads.

Exit status 75 (`EX_TEMPFAIL`) is the contract between `version::RESTART_EXIT_CODE` and the unit. The install script
writes `RestartForceExitStatus=75` and `SuccessExitStatus=75` so systemd restarts on it whatever `Restart=` says and
does not log a failed unit. Older units (`Restart=on-failure` only) restart on it anyway, being a non-zero exit.

## Limits
- The first update *from* a server older than rc.3 is performed by the old binary, which still tries `sudo`: swap
  and status are fine, the request fails, and one manual `sudo systemctl restart screentra-cast-server` is needed.
- The exit is abrupt (like a crash); PostgreSQL commits are unaffected, in-flight HTTP requests are cut.
- A unit with `Restart=no` and no forced exit status gets the legacy behaviour (500, manual restart).
