# Native rich content and PDF compatibility

The production reader uses Rust HTML parsing and an embedded AppKit `NSTextView`. Rust writes RTF for typography, tables, lists, code and links. Cached raster images are inserted as explicit `NSTextAttachment` objects after native RTF decoding; AppKit's RTF importer silently drops standard image groups, so those groups are not relied upon. The reader does not invoke the platform HTML importer, JavaScript, a webview, or publisher image requests. Missing cached images remain visible as unavailable notices.

The native document keeps the publication, title, metadata, typed article actions, copy notice and rich body in one scroll surface below the fixed toolbar. The native text views provide continuous selection, copy and external links. Winit's original view remains the window's content view, with the native reader attached as a child. A subclass with no additional instance variables composes AccessKit's controls and the native reader into one accessibility tree while preserving Winit's required memory layout. Native controls retain standard accessibility names. Its delegate resolves stored footnote anchors and scrolls to their native text range. Reader prose uses Georgia at the selected size, 1.85 line spacing and 1.3em paragraph spacing. Headings scale to 1.5em and tables adapt to the current width. The body adapts to the reference margins and a 780-point maximum width; attachments shrink and grow within the current body width.

Saved PDF links open in a PDFKit window that receives the exact stored bytes and records their SHA-256. It does not regenerate a compressed or simplified copy.

`tests/design_ui.rs` and the unit tests in `src/rich_content.rs` cover this rendering with synthetic content. `examples/make-fixture.rs` builds a disposable library for inspection. These checks are separate from inspection of the assembled app and the bundle lifecycle.

RTF cell and row terminators explicitly retain table context after nested paragraph groups close, so adjacent cells share a row instead of stacking vertically. A native geometry regression covers this.
