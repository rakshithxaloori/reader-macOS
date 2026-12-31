//! Exact stored bytes are handed to macOS PDFKit. No regenerated viewer copy.
#[cfg(target_os = "macos")]
mod macos {
    use crate::rich_content::native::native_color;
    use objc2::{
        AnyThread, DefinedClass, MainThreadOnly, define_class, msg_send, rc::Retained, sel,
    };
    use objc2_app_kit::{
        NSAccessibility, NSAppearance, NSAppearanceCustomization, NSAutoresizingMaskOptions,
        NSBackingStoreType, NSBezelStyle, NSBox, NSBoxType, NSButton, NSCellImagePosition, NSFont,
        NSImage, NSLineBreakMode, NSTextAlignment, NSTextField, NSView, NSWindow,
        NSWindowStyleMask,
    };
    use objc2_foundation::{
        MainThreadMarker, NSData, NSNotification, NSNotificationCenter, NSObject, NSObjectProtocol,
        NSPoint, NSRect, NSSize, NSString,
    };
    use objc2_pdf_kit::{
        PDFDocument, PDFThumbnailView, PDFView, PDFViewPageChangedNotification,
        PDFViewScaleChangedNotification,
    };
    use sha2::{Digest, Sha256};

    struct ViewerTargetIvars {
        view: Retained<PDFView>,
        document: Retained<PDFDocument>,
        page_label: Retained<NSTextField>,
        title_label: Retained<NSTextField>,
        buttons: Vec<Retained<NSButton>>,
        thumbnails: Retained<PDFThumbnailView>,
    }
    define_class!(
        #[unsafe(super(NSObject))]
        #[thread_kind = MainThreadOnly]
        #[ivars = ViewerTargetIvars]
        #[name = "ReadingListPdfToolbarTarget"]
        struct ViewerTarget;
        unsafe impl NSObjectProtocol for ViewerTarget {}
        impl ViewerTarget {
            #[unsafe(method(viewerAction:))]
            fn viewer_action(&self, sender: &NSButton) {
                let view = &self.ivars().view;
                unsafe {
                    match sender.tag() {
                        0 => view.goToPreviousPage(None),
                        1 => view.goToNextPage(None),
                        2 => { view.setAutoScales(false); view.zoomOut(None); }
                        3 => { view.setAutoScales(false); view.zoomIn(None); }
                        4 => view.setAutoScales(true),
                        5 => {
                            let thumbnails=&self.ivars().thumbnails;
                            let show=thumbnails.isHidden();
                            thumbnails.setHidden(!show);
                            if let Some(parent)=view.superview(){
                                let frame=view.frame();let x=if show{132.}else{0.};
                                view.setFrame(NSRect::new(NSPoint::new(x,0.),NSSize::new(parent.bounds().size.width-x,frame.size.height)));
                            }
                            view.layoutSubtreeIfNeeded();
                        },
                        _ => return,
                    }
                }
                self.refresh();
            }
            #[unsafe(method(pdfViewChanged:))]
            fn pdf_view_changed(&self, _notification: &NSNotification) {
                self.refresh();
            }
        }
    );
    impl ViewerTarget {
        fn refresh(&self) {
            let ivars = self.ivars();
            unsafe {
                let pages = ivars.document.pageCount();
                let page = ivars
                    .view
                    .currentPage()
                    .map(|page| ivars.document.indexForPage(&page) + 1)
                    .unwrap_or(1);
                ivars
                    .page_label
                    .setStringValue(&NSString::from_str(&format!("Page {page} of {pages}")));
                for (button, enabled) in ivars.buttons.iter().zip([
                    ivars.view.canGoToPreviousPage(),
                    ivars.view.canGoToNextPage(),
                    ivars.view.canZoomOut(),
                    ivars.view.canZoomIn(),
                    true,
                    true,
                ]) {
                    button.setEnabled(enabled);
                }
            }
        }
    }

    fn toolbar_button(
        mtm: MainThreadMarker,
        label: &str,
        symbol: Option<&str>,
        tag: isize,
        x: f64,
        width: f64,
    ) -> Retained<NSButton> {
        let button = unsafe {
            NSButton::buttonWithTitle_target_action(
                &NSString::from_str(if symbol.is_some() { "" } else { label }),
                None,
                Some(sel!(viewerAction:)),
                mtm,
            )
        };
        button.setTag(tag);
        button.setFrame(NSRect::new(NSPoint::new(x, 12.), NSSize::new(width, 32.)));
        button.setAutoresizingMask(NSAutoresizingMaskOptions::ViewMinXMargin);
        button.setBezelStyle(NSBezelStyle::AccessoryBarAction);
        button.setFont(Some(&NSFont::systemFontOfSize(12.)));
        button.setToolTip(Some(&NSString::from_str(label)));
        button.setAccessibilityLabel(Some(&NSString::from_str(label)));
        if let Some(symbol) = symbol {
            if let Some(image) = NSImage::imageWithSystemSymbolName_accessibilityDescription(
                &NSString::from_str(symbol),
                Some(&NSString::from_str(label)),
            ) {
                button.setImage(Some(&image));
                button.setImagePosition(NSCellImagePosition::ImageOnly);
            } else {
                button.setTitle(&NSString::from_str(label));
            }
        }
        button
    }

    pub struct PdfWindow {
        pub window: Retained<NSWindow>,
        pub view: Retained<PDFView>,
        pub document: Retained<PDFDocument>,
        pub original_sha256: String,
        toolbar: Retained<ViewerTarget>,
    }
    impl PdfWindow {
        /// Must be called on the UI thread. Retain this handle for the window's lifetime.
        pub fn open(bytes: &[u8], title: &str) -> Result<Self, String> {
            let mtm =
                MainThreadMarker::new().ok_or("PDF viewing must run on the macOS UI thread")?;
            if bytes.len() > 500_000_000 {
                return Err("Stored PDF exceeds viewer safety limit".into());
            }
            let data = NSData::with_bytes(bytes);
            let document = unsafe { PDFDocument::initWithData(PDFDocument::alloc(), &data) }
                .ok_or("Stored PDF could not be decoded")?;
            if unsafe { document.pageCount() } == 0 {
                return Err("Stored PDF has no pages".into());
            }
            let frame = NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(900.0, 1100.0));
            let window = unsafe {
                NSWindow::initWithContentRect_styleMask_backing_defer(
                    NSWindow::alloc(mtm),
                    frame,
                    NSWindowStyleMask::Titled
                        | NSWindowStyleMask::Closable
                        | NSWindowStyleMask::Resizable
                        | NSWindowStyleMask::Miniaturizable,
                    NSBackingStoreType::Buffered,
                    false,
                )
            };
            let root = NSView::initWithFrame(NSView::alloc(mtm), frame);
            let toolbar_view = NSView::initWithFrame(
                NSView::alloc(mtm),
                NSRect::new(NSPoint::new(0., 1044.), NSSize::new(900., 56.)),
            );
            toolbar_view.setAutoresizingMask(
                NSAutoresizingMaskOptions::ViewWidthSizable
                    | NSAutoresizingMaskOptions::ViewMinYMargin,
            );
            let title_label = NSTextField::labelWithString(&NSString::from_str(title), mtm);
            title_label.setFrame(NSRect::new(NSPoint::new(64., 18.), NSSize::new(394., 20.)));
            title_label.setAutoresizingMask(NSAutoresizingMaskOptions::ViewWidthSizable);
            title_label.setFont(Some(&NSFont::systemFontOfSize(14.)));
            title_label.setLineBreakMode(NSLineBreakMode::ByTruncatingTail);
            title_label.setToolTip(Some(&NSString::from_str(title)));
            toolbar_view.addSubview(&title_label);
            let page_label = NSTextField::labelWithString(&NSString::from_str(""), mtm);
            page_label.setFrame(NSRect::new(NSPoint::new(566., 19.), NSSize::new(112., 18.)));
            page_label.setAutoresizingMask(NSAutoresizingMaskOptions::ViewMinXMargin);
            page_label.setAlignment(NSTextAlignment::Center);
            page_label.setFont(Some(&NSFont::systemFontOfSize(12.)));
            toolbar_view.addSubview(&page_label);
            let mut buttons = vec![
                toolbar_button(mtm, "Previous page", Some("chevron.left"), 0, 482., 32.),
                toolbar_button(mtm, "Next page", Some("chevron.right"), 1, 522., 32.),
                toolbar_button(mtm, "Zoom out", Some("minus.magnifyingglass"), 2, 692., 32.),
                toolbar_button(mtm, "Zoom in", Some("plus.magnifyingglass"), 3, 732., 32.),
                toolbar_button(mtm, "Fit page", None, 4, 778., 100.),
            ];
            let thumbnails_button = toolbar_button(
                mtm,
                "Show or hide page thumbnails",
                Some("sidebar.left"),
                5,
                20.,
                32.,
            );
            thumbnails_button.setAutoresizingMask(NSAutoresizingMaskOptions::ViewMaxXMargin);
            buttons.push(thumbnails_button);
            let view = unsafe {
                PDFView::initWithFrame(
                    PDFView::alloc(mtm),
                    NSRect::new(NSPoint::new(0., 0.), NSSize::new(900., 1044.)),
                )
            };
            view.setAutoresizingMask(
                NSAutoresizingMaskOptions::ViewWidthSizable
                    | NSAutoresizingMaskOptions::ViewHeightSizable,
            );
            let thumbnails = unsafe {
                PDFThumbnailView::initWithFrame(
                    PDFThumbnailView::alloc(mtm),
                    NSRect::new(NSPoint::new(0., 0.), NSSize::new(132., 1044.)),
                )
            };
            thumbnails.setAutoresizingMask(NSAutoresizingMaskOptions::ViewHeightSizable);
            thumbnails.setHidden(true);
            unsafe {
                thumbnails.setPDFView(Some(&view));
                thumbnails.setThumbnailSize(NSSize::new(98., 132.));
                thumbnails.setMaximumNumberOfColumns(1);
                thumbnails.setAllowsMultipleSelection(false);
            }
            let toolbar = ViewerTarget::alloc(mtm).set_ivars(ViewerTargetIvars {
                view: view.clone(),
                document: document.clone(),
                page_label,
                title_label,
                buttons,
                thumbnails: thumbnails.clone(),
            });
            let toolbar: Retained<ViewerTarget> = unsafe { msg_send![super(toolbar), init] };
            for button in &toolbar.ivars().buttons {
                unsafe {
                    button.setTarget(Some(&toolbar));
                }
                toolbar_view.addSubview(button);
            }
            let separator = NSBox::initWithFrame(
                NSBox::alloc(mtm),
                NSRect::new(NSPoint::new(0., 0.), NSSize::new(900., 1.)),
            );
            separator.setBoxType(NSBoxType::Separator);
            separator.setAutoresizingMask(NSAutoresizingMaskOptions::ViewWidthSizable);
            toolbar_view.addSubview(&separator);
            root.addSubview(&view);
            root.addSubview(&thumbnails);
            root.addSubview(&toolbar_view);
            unsafe {
                window.setReleasedWhenClosed(false);
                window.setContentMinSize(NSSize::new(650., 420.));
                view.setDocument(Some(&document));
                view.setAutoScales(true);
                let center = NSNotificationCenter::defaultCenter();
                for name in [
                    PDFViewPageChangedNotification,
                    PDFViewScaleChangedNotification,
                ] {
                    center.addObserver_selector_name_object(
                        &toolbar,
                        sel!(pdfViewChanged:),
                        Some(name),
                        Some(&view),
                    );
                }
                window.setContentView(Some(&root));
                window.setTitle(&NSString::from_str(title));
                window.center();
            }
            toolbar.refresh();
            let viewer = Self {
                window,
                view,
                document,
                original_sha256: format!("{:x}", Sha256::digest(bytes)),
                toolbar,
            };
            viewer.set_appearance(crate::theme::Appearance::Light);
            viewer.window.makeKeyAndOrderFront(None);
            Ok(viewer)
        }
        /// Change viewer chrome only; the original document and its pages stay intact.
        pub fn set_appearance(&self, appearance: crate::theme::Appearance) {
            let colors = appearance.palette();
            let name = NSString::from_str(match appearance {
                crate::theme::Appearance::Light => "NSAppearanceNameAqua",
                crate::theme::Appearance::Dark => "NSAppearanceNameDarkAqua",
            });
            let native_appearance = NSAppearance::appearanceNamed(&name);
            self.window.setAppearance(native_appearance.as_deref());
            self.window
                .setBackgroundColor(Some(&native_color(colors.paper)));
            let toolbar = self.toolbar.ivars();
            unsafe {
                self.view.setBackgroundColor(&native_color(colors.sidebar));
                toolbar
                    .thumbnails
                    .setBackgroundColor(Some(&native_color(colors.sidebar)));
            }
            toolbar
                .title_label
                .setTextColor(Some(&native_color(colors.ink)));
            toolbar
                .page_label
                .setTextColor(Some(&native_color(colors.muted)));
            for button in &toolbar.buttons {
                button.setContentTintColor(Some(&native_color(colors.green)));
            }
        }
    }
    impl Drop for PdfWindow {
        fn drop(&mut self) {
            // NSNotificationCenter does not own selector observers. Remove them
            // before the target and view leave this owner.
            unsafe {
                NSNotificationCenter::defaultCenter().removeObserver(&self.toolbar);
            }
        }
    }
    /// Text and document metadata of a saved PDF link. Safe off the UI thread.
    pub fn article_text(bytes: &[u8]) -> Result<super::PdfText, String> {
        let data = NSData::with_bytes(bytes);
        let document = unsafe { PDFDocument::initWithData(PDFDocument::alloc(), &data) }
            .ok_or("The PDF could not be decoded")?;
        if unsafe { document.isLocked() } {
            return Err("The PDF is password protected".into());
        }
        let attributes = unsafe { document.documentAttributes() };
        let attribute = |key: &NSString| {
            attributes
                .as_ref()
                .and_then(|a| a.objectForKey(key.as_ref()))
                .and_then(|value| value.downcast::<NSString>().ok())
                .map(|value| value.to_string().trim().to_owned())
                .filter(|value| !value.is_empty())
        };
        let pages = (0..unsafe { document.pageCount() }.min(super::PDF_PAGE_LIMIT))
            .map(|index| {
                unsafe { document.pageAtIndex(index) }
                    .and_then(|page| unsafe { page.string() })
                    .map(|text| text.to_string())
                    .unwrap_or_default()
            })
            .collect();
        Ok(super::PdfText {
            title: attribute(unsafe { objc2_pdf_kit::PDFDocumentTitleAttribute }),
            author: attribute(unsafe { objc2_pdf_kit::PDFDocumentAuthorAttribute }),
            pages,
        })
    }
}
#[cfg(target_os = "macos")]
pub use macos::{PdfWindow, article_text};

/// Pages read from a saved PDF link; later pages stay viewable in the PDF window.
pub const PDF_PAGE_LIMIT: usize = 400;
/// PDFKit text of a saved PDF link, one string per page.
#[derive(Clone, Debug, Default)]
pub struct PdfText {
    pub title: Option<String>,
    pub author: Option<String>,
    pub pages: Vec<String>,
}
