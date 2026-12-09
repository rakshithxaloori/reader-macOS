# Invariants

Properties the code relies on without stating them, and how each is checked.
`tests/invariants.rs` holds the property and model-based tests against the real
code. Small pure functions were also proved over every input with
[Kani](https://model-checking.github.io/kani/) on verbatim copies (the app crate
links SQLCipher and AppKit, which Kani cannot load); those proofs live outside
the repo.

| Invariant | Checked by |
| --- | --- |
| `normalize_url` is idempotent, drops fragments and accepts its own output, so one URL is one article | 300,000 adversarial URLs |
| Library state matches a model across random save/read/archive/favorite/shelve/delete/re-save; counts and list queries agree; deleted articles keep no job; RSS never resurrects | model-based test |
| Every entry a sliding RSS window ever shows arrives once; deleted entries stay deleted | model-based test |
| Only a prolog DOCTYPE counts as a DTD; quoted `<!DOCTYPE` in content is text | unit cases + replay test |
| Only the owner's "save <url>" / "<url> save" note to self, after activation, saves; keys are device-stable and unambiguous; `bare_jid` is idempotent | property tests |
| Cache stays under 20 MB on disk; a download that began before an archive never lands after it | property test |
| Cache generations never decrease, and the index stays bounded however many articles are archived or deleted (they fold into `floor` past 10,000) | regression tests |
| A saved copy survives a crash at any point of `saved_put` | crash-state test |
| With `intake.lock` held, a stale leader row never blocks intake | regression test |
| Quit/disable mid-fetch never spends a job attempt | regression test |
| `public_ip` matches IANA's non-global IPv4 registry exactly; mapped, NAT64 and 6to4 IPv6 inherit the IPv4 verdict; other public IPv6 is 2000::/3 outside documentation and protocol space | Kani |
| Version tags round-trip; only strictly newer releases are offered; a download is complete only at its declared length | property test + Kani |
| Reading time, retry backoff, daily update check, sort toggle | Kani |
| The Inbox sweep archives only Inbox articles untouched for the chosen days; Up Next, favorites and the Library stay, and read state never changes | regression test |

Not an invariant: "archived implies read". An archived article may be marked
unread, and Matter imports can arrive archived but unread.

Not covered: macOS-only code (PDFKit, the AppKit reader, WKWebView embeds, the
updater swap), the WhatsApp wire protocol and the magazine renderer.
