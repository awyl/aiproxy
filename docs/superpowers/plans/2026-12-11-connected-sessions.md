# Connected Pi sessions

**Goal:** Show active Pi sessions on the signed-in dashboard. Reuse Git-derived project identity for the future board connector.

- [x] Test project discovery: root commit convention, origin fallback, shallow history, and non-Git directory.
- [x] Test authenticated presence registration, dashboard protection, multiple independent sessions, and expiry.
- [x] Wire a non-blocking Pi heartbeat into the existing extension. No new client configuration.
- On graceful shutdown, send `DELETE /v1/presence/{id}` with the same auth as the heartbeat. Repeating the request returns `204`. The 65-second timeout still covers crashes and network failures. The dashboard reflects deletion on its next poll.
- [x] Verify with actual Pi processes and a disposable gateway. No Work Board pickup or session switching in this slice.
