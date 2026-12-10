# Feature parity map: teams-linux-rs vs Portal for Teams

## Context
Portal for Teams is Microsoft's full web app inside Electron, plus desktop extras. This app reimplements Teams natively in Rust, so each missing feature has to be built. This map lists the gaps, orders them, and says what can be reused.

Based on static reading of both apps; "works" means wired to the service, not tested live unless marked done.

## Already at parity
1:1 and group chat (edit, delete, reactions, mentions, rich text, images, typing, read receipts, search), reading and posting in channels, calendar create/edit/delete, presence and status message, native notifications, meeting join by link, lobby admit, background blur, screen share (experimental).

## The map
Effort: **S** days, **M** 1-2 weeks, **L** several weeks, **XL** months (rough estimates).
"Reuse": backend code already exists but the app doesn't call it. "New protocol": the requests must first be worked out by observing the web client.

### Phase 0: make what exists reliable
| Item | Effort | Notes |
|---|---|---|
| ~~Live-test a normal meeting: audio both ways, camera, screen share both ways~~ | Done | Passed 2026-12-10 on a local build with the GPU, view-only and pane changes |
| Merge PR #9 (GPU) and PR #10 (view-only message) | S | Waiting on maintainer |
| Explain the HTTP 412 on join | S | Diagnostic code is in `git stash` |
| Stop loading `.env` from the working directory (`src/main.rs:200`) | S | Security audit finding |
| Fix `controller_ack_and_pcm_media_...` failing test | S | Fails on `main` |

### Phase 1: desktop integration (best value for effort, no new protocol)
| Gap | Effort | Reuse |
|---|---|---|
| Single instance | S | `zbus`, already used in `src/desktop_notifications.rs` |
| `msteams:` and meeting links open the app | S | `MimeType` + `%u` in `packaging/*.desktop`; link parser in `src/meeting.rs:52` |
| Tray icon, close to tray, unread badge | M | `zbus` (StatusNotifierItem) |
| Autostart, global mute/camera shortcuts | M | `ashpd` portals, already a dependency |
| Idle/away outside GNOME | S | `src/desktop_presence.rs` |
| Spellcheck | M | New dependency |
| ~~Drag to resize the call's chat and participants panes~~ | Done | Branch `feat/resizable-call-panes`, tested live 2026-12-10; no pull request yet |
| Drag to resize the screen-share thumbnail rail (`src/meeting.rs:1445`) and the Teams sidebar (fixed 360 px, `src/main.rs:9438`) | S | Same splitter |

### Phase 2: everyday chat, files, calendar
| Gap | Effort | Reuse |
|---|---|---|
| Channels: reactions, edit/delete, mentions, typing | M | `vendor/ost/src/api/teams.rs:720`; chat equivalents in the app |
| Native file download | S | `api/files.rs:715` (validate filenames and paths) |
| Files tab: browse, recents, search, rename, share | L | `api/files.rs`, `api/filesearch.rs` |
| Meeting RSVP | S-M | New protocol |
| Join by meeting ID and passcode | S | `api/calendar.rs:368` |
| Forward, pin, mark unread, scheduled send | M | Pin list in `api/chat.rs:5648`; rest new protocol |
| GIF and sticker pickers | M | UI exists, no catalog (`src/emoji_picker.rs:47`) |
| Month view, full recurrence | M | `src/calendar.rs` |
| Create, join, manage teams and channels | M | `api/teams.rs` |
| Activity feed | L | New protocol |
| Notes tab; hide or finish dead buttons | M | `api/notes.rs` |

### Phase 3: meetings and calls
| Gap | Effort | Reuse |
|---|---|---|
| Raise hand, in-meeting reactions | M | New protocol; `src/call_session.rs` control requests |
| Mute/remove others, deny from lobby | M | Same, next to `admit_request` |
| Switch devices during a call | M | `src/meeting.rs:1780` |
| Pin/spotlight, layout choice, pop-out window | M | `src/meeting.rs` |
| Live captions and transcripts | L | `api/transcripts.rs` for past meetings; live is new protocol |
| Recordings and Recap tab | M | `api/recordings.rs`, `api/transcripts.rs` |
| Virtual and custom backgrounds | M | Segmentation already in `src/background_blur.rs` |
| Call history, hold, transfer, add participant | L | New protocol |
| Breakout rooms, voicemail, phone (PSTN) | XL | New protocol |

### Phase 4: the hard ones
| Gap | Effort | Notes |
|---|---|---|
| View-only streams, town halls, webinars | XL | Needs a stream player. Captured so far: join with `"stream": {}`, `broadcast` modality. How video is delivered is unknown; DRM could block it |
| Apps, tab apps, bots, message extensions | XL | These are web apps and need an embedded browser. Recommend "open in browser" instead |
| Interactive Adaptive Cards (submit, inputs) | L | Rendering exists (`src/message_body.rs:3257`) |
| Screen reader accessibility | XL | Depends on Iced support |

### Phase 5: accounts and enterprise
| Gap | Effort | Notes |
|---|---|---|
| Multi-account, guest/tenant switching | L | App assumes one session |
| Personal accounts | L | Different services |
| Intune SSO, security keys, client certificates, proxy | L | Only if your organization requires them |

## Not recommended
Platform spoofing, MQTT/Home Assistant, custom CSS (no web page to style), auto-update (dnf handles it), expanding "keep online".

## Suggested order
Phase 0 → Phase 1 → file download, RSVP, channel actions → raise hand and reactions. Keep Portal for Teams for apps, streams and breakout rooms.

Full parity is not a realistic target for a small project: Microsoft changes these private APIs without notice. Each "new protocol" item also adds to the terms-of-service risk noted in the security audit.

## How to work each item
- One branch and one PR per feature, following `AGENTS.md` (demo or synthetic data, strings in `locales/`, record checks run).
- For "new protocol" items, capture the web client with a redacting debug-port script (we used one for the view-only bug).

## Verification
Per feature: `cargo test -j16 --locked --bin teams-linux-rs -- --test-threads=1`, a `--demo` run for UI changes, then one live check against Portal for Teams doing the same action.
