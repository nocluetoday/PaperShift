mod archive;
mod convert;
mod docx;
mod markup;
mod office;
mod pdf;
mod word;

use convert::{Format, Saved, targets};
use objc2::{
    DefinedClass, MainThreadOnly, define_class, msg_send,
    rc::Retained,
    runtime::{AnyObject, ProtocolObject, Sel},
    sel,
};
use objc2_app_kit::*;
use objc2_foundation::{
    MainThreadMarker, NSArray, NSNotification, NSObjectProtocol, NSPoint, NSRect, NSSize, NSString,
    NSTimer, NSURL, ns_string,
};
use std::{
    cell::{OnceCell, RefCell},
    path::PathBuf,
    thread::{self, JoinHandle},
};

type Job = JoinHandle<Result<Saved, String>>;
#[derive(Default)]
struct State {
    controls: OnceCell<Controls>,
    source: RefCell<Option<PathBuf>>,
    saved: RefCell<Option<PathBuf>>,
    saved_text: RefCell<String>,
    job: RefCell<Option<Job>>,
}
struct Controls {
    paste: Retained<NSButton>,
    editor: Retained<NSTextView>,
    scroll: Retained<NSScrollView>,
    markdown: Retained<NSButton>,
    choose: Retained<NSButton>,
    format: Retained<NSPopUpButton>,
    convert: Retained<NSButton>,
    reveal: Retained<NSButton>,
    panel: Retained<NSBox>,
    icon: Retained<NSImageView>,
    title: Retained<NSTextField>,
    detail: Retained<NSTextField>,
    status: Retained<NSTextField>,
    spinner: Retained<NSProgressIndicator>,
}

fn rect(x: f64, y: f64, w: f64, h: f64) -> NSRect {
    NSRect::new(NSPoint::new(x, y), NSSize::new(w, h))
}
fn string(s: &str) -> Retained<NSString> {
    NSString::from_str(s)
}

define_class!(
    // The content view and its controls stay on the main thread. Only owned
    // paths and a format are sent to the worker.
    #[unsafe(super = NSView)]
    #[thread_kind = MainThreadOnly]
    #[ivars = State]
    struct Converter;

    unsafe impl NSObjectProtocol for Converter {}
    unsafe impl NSApplicationDelegate for Converter {
        #[unsafe(method(applicationDidFinishLaunching:))]
        fn launched(&self,_:&NSNotification){
            #[allow(deprecated)]
            NSApplication::sharedApplication(self.mtm()).activateIgnoringOtherApps(true);
        }
        #[unsafe(method(application:openFile:))]
        fn open_file(&self,_:&NSApplication,name:&NSString)->bool {self.select(PathBuf::from(name.to_string()))}
        #[unsafe(method(applicationShouldTerminateAfterLastWindowClosed:))]
        fn quit_after_close(&self,_:&NSApplication)->bool {true}
        #[unsafe(method(applicationShouldTerminate:))]
        fn quit(&self,_:&NSApplication)->NSApplicationTerminateReply {
            if !self.can_discard(){NSApplicationTerminateReply::TerminateCancel}else{NSApplicationTerminateReply::TerminateNow}
        }
    }
    unsafe impl NSWindowDelegate for Converter {
        #[unsafe(method(windowShouldClose:))]
        fn can_close(&self,_:&NSWindow)->bool{self.can_discard()}
    }
    unsafe impl NSDraggingDestination for Converter {
        #[unsafe(method(draggingEntered:))]
        fn entered(&self,_:&ProtocolObject<dyn NSDraggingInfo>)->NSDragOperation{
            if self.busy(){return NSDragOperation::None}
            self.ui().panel.setBorderColor(&NSColor::controlAccentColor());
            NSDragOperation::Copy
        }
        #[unsafe(method(draggingExited:))]
        fn exited(&self,_:Option<&ProtocolObject<dyn NSDraggingInfo>>){
            self.ui().panel.setBorderColor(&NSColor::separatorColor());
        }
        #[unsafe(method(performDragOperation:))]
        fn dropped(&self,sender:&ProtocolObject<dyn NSDraggingInfo>)->bool{
            self.ui().panel.setBorderColor(&NSColor::separatorColor());
            let pb=sender.draggingPasteboard();
            if pb.pasteboardItems().is_some_and(|a|a.count()>1){
                self.error("Drop one document at a time.");
                return false.into();
            }
            let path=pb.stringForType(unsafe{NSPasteboardTypeFileURL})
                .and_then(|s|NSURL::URLWithString(&s)).and_then(|url|url.to_file_path());
            path.is_some_and(|p|self.select(p))
        }
    }
    impl Converter {
        #[unsafe(method(openText:))]
        fn open_text(&self,_:&AnyObject){self.focus_draft()}

        #[unsafe(method(paste:))]
        fn paste_clipboard(&self,_:&AnyObject){self.show_text()}

        #[unsafe(method(pasteText:))]
        fn paste_text(&self,_:&AnyObject){self.show_text()}

        #[unsafe(method(choose:))]
        fn choose(&self,_:&AnyObject){
            if self.busy(){return}
            let panel=NSOpenPanel::openPanel(self.mtm());
            let types:Vec<_>=convert::TYPES.iter().map(|s|string(s)).collect();
            #[allow(deprecated)]
            panel.setAllowedFileTypes(Some(&NSArray::from_retained_slice(&types)));
            if panel.runModal()==NSModalResponseOK && let Some(path)=panel.URL().and_then(|u|u.to_file_path()){
                self.select(path);
            }
        }
        #[unsafe(method(changed:))]
        fn changed(&self,_:&AnyObject){ self.refresh() }

        #[unsafe(method(reveal:))]
        fn reveal(&self,_:&AnyObject){
            if let Some(path)=self.ivars().saved.borrow().as_ref() && let Some(url)=NSURL::from_file_path(path){
                NSWorkspace::sharedWorkspace().activateFileViewerSelectingURLs(&NSArray::from_retained_slice(&[url]));
            }
        }
        #[unsafe(method(convert:))]
        fn convert(&self,_:&AnyObject){
            if self.busy(){return}
            let job=if self.editing(){
                match self.save_draft(){
                    Ok(Some(job))=>job,
                    Ok(None)=>return,
                    Err(e)=>{self.error(&e);return}
                }
            }else{
                let Some((path,format))=self.selection() else{return};
                thread::spawn(move||convert::convert(&path,format))
            };
            self.refresh();
            self.toggle(true);
            self.ui().status.setStringValue(ns_string!("Converting…"));
            self.ivars().job.replace(Some(job));
            // The run loop retains the timer until completion.
            unsafe{NSTimer::scheduledTimerWithTimeInterval_target_selector_userInfo_repeats(0.08,self,sel!(poll:),None,true)};
        }
        #[unsafe(method(poll:))]
        fn poll(&self,timer:&NSTimer){
            if !self.ivars().job.borrow().as_ref().is_some_and(JoinHandle::is_finished){return}
            timer.invalidate();
            let Some(job)=self.ivars().job.take() else{return};
            self.toggle(false);
            match job.join().unwrap_or_else(|_|Err("Conversion stopped unexpectedly.".into())){
                Ok(saved)=>{
                    let ui=self.ui();
                    if self.editing(){self.ivars().saved_text.replace(ui.editor.string().to_string());}
                    let name=saved.path.file_name().unwrap_or_default().to_string_lossy();
                    let msg=if saved.skipped>0 {format!("Saved without {} linked image(s) · {name}",saved.skipped)}else{format!("Saved  {name}")};
                    ui.status.setStringValue(&string(&msg));
                    ui.status.setToolTip(Some(&string(&saved.path.to_string_lossy())));
                    ui.reveal.setHidden(false);
                    self.ivars().saved.replace(Some(saved.path));
                    self.symbol("checkmark.circle.fill",&NSColor::systemGreenColor());
                },
                Err(e)=>self.error(&e),
            }
        }
    }
);

impl Converter {
    fn editing(&self) -> bool {
        !self.ui().scroll.isHidden()
    }

    fn can_discard(&self) -> bool {
        if self.busy() {
            return false;
        }
        let text = self.ui().editor.string().to_string();
        if text.is_empty() || text == *self.ivars().saved_text.borrow() {
            return true;
        }
        let alert = NSAlert::new(self.mtm());
        alert.setMessageText(ns_string!("Discard unsaved text?"));
        alert.setInformativeText(ns_string!(
            "Your pasted text will be lost when you close PaperShift."
        ));
        alert.addButtonWithTitle(ns_string!("Keep Editing"));
        alert.addButtonWithTitle(ns_string!("Discard"));
        if alert.runModal() == NSAlertFirstButtonReturn {
            if !self.editing() {
                self.show_text()
            }
            return false;
        }
        self.ivars().saved_text.replace(text);
        true
    }

    fn set_mode(&self, editing: bool, formats: &[Format]) {
        let ui = self.ui();
        let previous = if self.editing() {
            self.text_format()
        } else {
            self.selection().map(|s| s.1)
        };
        ui.format.removeAllItems();
        for f in formats {
            ui.format.addItemWithTitle(&string(f.title()))
        }
        let index = formats
            .iter()
            .position(|f| Some(*f) == previous)
            .unwrap_or(0);
        ui.format.selectItemAtIndex(index as isize);
        ui.scroll.setHidden(!editing);
        ui.markdown.setHidden(!editing);
        ui.title.setHidden(editing);
        ui.detail.setHidden(editing);
        ui.paste.setTitle(&string(if editing {
            "Paste"
        } else if ui.editor.string().is_empty() {
            "Paste Text"
        } else {
            "Resume Text"
        }));
        ui.convert
            .setTitle(&string(if editing { "Save As…" } else { "Convert" }));
        ui.convert
            .setKeyEquivalent(&string(if editing { "" } else { "\r" }));
        self.toggle(false);
        self.refresh();
    }

    fn focus_draft(&self) {
        if self.busy() {
            return;
        }
        self.set_mode(true, convert::TEXT_TARGETS);
        if let Some(window) = self.window() {
            window.makeFirstResponder(Some(&self.ui().editor));
        }
    }
    fn show_text(&self) {
        if self.busy() {
            return;
        }
        let ui = self.ui();
        let paste = self.editing() || ui.editor.string().is_empty();
        self.focus_draft();
        if paste
            && NSPasteboard::generalPasteboard()
                .stringForType(unsafe { NSPasteboardTypeString })
                .is_some()
        {
            unsafe { ui.editor.paste(None) }
        }
    }
    fn text_format(&self) -> Option<Format> {
        convert::TEXT_TARGETS
            .get(self.ui().format.indexOfSelectedItem() as usize)
            .copied()
    }
    fn save_draft(&self) -> Result<Option<Job>, String> {
        use convert::Format::{Markdown, Rtf, Text};
        let ui = self.ui();
        let text = ui.editor.string();
        if text.to_string().trim().is_empty() {
            return Err("Paste or type some text first.".into());
        }
        let target = self.text_format().ok_or("Select an output format.")?;
        let (source, bytes) = if ui.markdown.state() == NSControlStateValueOn {
            (Markdown, text.to_string().into_bytes())
        } else if target == Text {
            (Text, text.to_string().into_bytes())
        } else {
            let range = objc2_foundation::NSRange::new(0, text.length());
            let data = ui
                .editor
                .RTFFromRange(range)
                .ok_or("Couldn’t read formatted text.")?;
            (Rtf, data.to_vec())
        };
        let panel = NSSavePanel::savePanel(self.mtm());
        #[allow(deprecated)]
        panel.setAllowedFileTypes(Some(&NSArray::from_retained_slice(&[string(target.ext())])));
        panel.setExtensionHidden(false);
        panel.setNameFieldStringValue(&string(&format!("Untitled.{}", target.ext())));
        if panel.runModal() != NSModalResponseOK {
            return Ok(None);
        }
        let dest = panel
            .URL()
            .and_then(|url| url.to_file_path())
            .ok_or("Choose a local file.")?;
        Ok(Some(thread::spawn(move || {
            convert::save_text(bytes, source, target, dest)
        })))
    }

    fn busy(&self) -> bool {
        self.ivars().job.borrow().is_some()
    }
    fn ui(&self) -> &Controls {
        self.ivars()
            .controls
            .get()
            .expect("controls installed before launch")
    }
    fn symbol(&self, name: &str, color: &NSColor) {
        let image =
            NSImage::imageWithSystemSymbolName_accessibilityDescription(&string(name), None);
        self.ui().icon.setContentTintColor(Some(color));
        self.ui().icon.setImage(image.as_deref());
    }
    fn toggle(&self, busy: bool) {
        let ui = self.ui();
        ui.choose.setEnabled(!busy);
        ui.format.setEnabled(!busy);
        ui.convert.setEnabled(!busy);
        ui.paste.setEnabled(!busy);
        ui.markdown.setEnabled(!busy);
        ui.editor.setEditable(!busy);
        ui.icon.setHidden(busy || self.editing());
        ui.spinner.setHidden(!busy);
        unsafe {
            if busy {
                ui.spinner.startAnimation(None)
            } else {
                ui.spinner.stopAnimation(None)
            }
        }
    }
    fn selection(&self) -> Option<(PathBuf, Format)> {
        let path = self.ivars().source.borrow().clone()?;
        let idx = self.ui().format.indexOfSelectedItem() as usize;
        Some((path.clone(), *targets(&path).get(idx)?))
    }
    fn select(&self, path: PathBuf) -> bool {
        if self.busy() {
            return false;
        }
        let formats = targets(&path);
        if formats.is_empty() || !path.is_file() {
            self.error("Choose a supported file. Folders aren’t supported.");
            return false;
        }
        let ui = self.ui();
        self.set_mode(false, &formats);
        ui.title.setStringValue(&string(
            &path.file_name().unwrap_or_default().to_string_lossy(),
        ));
        ui.title.setToolTip(Some(&string(&path.to_string_lossy())));
        self.ivars().source.replace(Some(path));
        self.toggle(false);
        self.refresh();
        true
    }
    fn error(&self, msg: &str) {
        self.ui().status.setFrame(rect(22., 17., 610., 21.));
        self.ui().reveal.setHidden(true);
        self.ui().status.setStringValue(&string(msg));
        self.ui().status.setToolTip(Some(&string(msg)));
        self.ui()
            .status
            .setTextColor(Some(&NSColor::systemRedColor()));
    }
    fn refresh(&self) {
        let ui = self.ui();
        ui.reveal.setHidden(true);
        ui.status.setFrame(rect(22., 17., 468., 21.));
        ui.status
            .setStringValue(ns_string!("Saves a new copy beside the original."));
        ui.status
            .setTextColor(Some(&NSColor::secondaryLabelColor()));
        ui.status.setToolTip(None);
        if self.editing() {
            ui.status
                .setStringValue(&string(if ui.markdown.state() == NSControlStateValueOn {
                    "Markdown syntax will be interpreted."
                } else {
                    "Edit text, then choose Save As."
                }));
            return;
        }
        self.symbol("doc.badge.plus", &NSColor::controlAccentColor());
        if let Some((path, format)) = self.selection() {
            ui.detail.setStringValue(&string(format.hint(&path)));
            self.symbol("doc.text.fill", &NSColor::controlAccentColor());
        }
    }
    fn label(&self, text: &str, frame: NSRect, size: f64) -> Retained<NSTextField> {
        let label = NSTextField::labelWithString(&string(text), self.mtm());
        label.setFrame(frame);
        label.setFont(Some(&NSFont::systemFontOfSize(size)));
        label.setTextColor(Some(&NSColor::secondaryLabelColor()));
        label.setLineBreakMode(NSLineBreakMode::ByTruncatingMiddle);
        self.addSubview(&label);
        label
    }
    fn button(&self, title: &str, action: Sel, frame: NSRect) -> Retained<NSButton> {
        // All actions are one-argument methods on this view.
        let b = unsafe {
            NSButton::buttonWithTitle_target_action(
                &string(title),
                Some(self),
                Some(action),
                self.mtm(),
            )
        };
        b.setControlSize(NSControlSize::Large);
        b.setFrame(frame);
        self.addSubview(&b);
        b
    }
    fn setup(&self) {
        let mtm = self.mtm();
        self.registerForDraggedTypes(&NSArray::from_slice(&[unsafe { NSPasteboardTypeFileURL }]));
        let choose = self.button("Choose File…", sel!(choose:), rect(17., 324., 130., 40.));
        let paste = self.button("Paste Text", sel!(pasteText:), rect(151., 324., 126., 40.));
        self.label("to", rect(289., 336., 24., 18.), 14.);
        let format = NSPopUpButton::initWithFrame_pullsDown(
            NSPopUpButton::alloc(mtm),
            rect(314., 324., 204., 40.),
            false,
        );
        format.setControlSize(NSControlSize::Large);
        format.addItemWithTitle(ns_string!("PDF"));
        format.setEnabled(false);
        unsafe {
            format.setTarget(Some(self));
            format.setAction(Some(sel!(changed:)))
        };
        self.addSubview(&format);
        let convert = self.button("Convert", sel!(convert:), rect(526., 324., 112., 40.));
        convert.setKeyEquivalent(ns_string!("\r"));
        convert.setBezelColor(Some(&NSColor::controlAccentColor()));
        convert.setEnabled(false);
        let panel = NSBox::initWithFrame(NSBox::alloc(mtm), rect(20., 58., 614., 252.));
        panel.setBoxType(NSBoxType::Custom);
        panel.setTitlePosition(NSTitlePosition::NoTitle);
        panel.setCornerRadius(16.);
        panel.setBorderWidth(1.);
        panel.setBorderColor(&NSColor::separatorColor());
        panel.setFillColor(&NSColor::controlBackgroundColor());
        self.addSubview(&panel);
        let icon = NSImageView::initWithFrame(NSImageView::alloc(mtm), rect(301., 192., 52., 46.));
        icon.setImageScaling(NSImageScaling::ScaleProportionallyUpOrDown);
        self.addSubview(&icon);
        let spinner = NSProgressIndicator::initWithFrame(
            NSProgressIndicator::alloc(mtm),
            rect(311., 199., 32., 32.),
        );
        spinner.setStyle(NSProgressIndicatorStyle::Spinning);
        spinner.setHidden(true);
        self.addSubview(&spinner);
        let title = self.label("Drop a document here", rect(40., 155., 574., 25.), 18.);
        title.setTextColor(Some(&NSColor::labelColor()));
        title.setFont(Some(&NSFont::boldSystemFontOfSize(18.)));
        title.setAlignment(NSTextAlignment::Center);
        let detail = self.label(
            "Word, PDF, Markdown, RTF, ODT, HTML, TXT, PPTX or XLSX",
            rect(28., 129., 598., 20.),
            13.,
        );
        detail.setAlignment(NSTextAlignment::Center);
        let status = self.label("", rect(22., 17., 468., 21.), 13.);
        let reveal = self.button("Show in Finder", sel!(reveal:), rect(499., 11., 140., 32.));
        reveal.setControlSize(NSControlSize::Regular);
        let scroll = NSTextView::scrollableTextView(mtm);
        scroll.setFrame(rect(32., 100., 590., 198.));
        scroll.setHidden(true);
        let editor = scroll
            .documentView()
            .unwrap()
            .downcast::<NSTextView>()
            .unwrap();
        editor.setRichText(true);
        editor.setImportsGraphics(false);
        editor.setAllowsUndo(true);
        editor.setAutomaticQuoteSubstitutionEnabled(false);
        editor.setAutomaticDashSubstitutionEnabled(false);
        editor.setAutomaticSpellingCorrectionEnabled(false);
        editor.setTextContainerInset(NSSize::new(8., 8.));
        editor.setFont(Some(&NSFont::systemFontOfSize(15.)));
        self.addSubview(&scroll);
        let markdown = unsafe {
            NSButton::checkboxWithTitle_target_action(
                ns_string!("Read as Markdown"),
                Some(self),
                Some(sel!(changed:)),
                mtm,
            )
        };
        markdown.setFrame(rect(36., 67., 190., 26.));
        markdown.setHidden(true);
        self.addSubview(&markdown);
        let _ = self.ivars().controls.set(Controls {
            scroll,
            editor,
            markdown,
            paste,
            choose,
            format,
            convert,
            reveal,
            panel,
            icon,
            title,
            detail,
            status,
            spinner,
        });
        self.refresh();
    }
}

fn main() {
    if std::env::args_os()
        .nth(1)
        .is_some_and(|a| a == "--renderer-path")
    {
        println!("{}/PaperShiftRender", env!("OUT_DIR"));
        return;
    }
    let mtm = MainThreadMarker::new().expect("main thread");
    let app = NSApplication::sharedApplication(mtm);
    app.setActivationPolicy(NSApplicationActivationPolicy::Regular);
    let menu = NSMenu::new(mtm);
    let item = NSMenuItem::new(mtm);
    let actions = NSMenu::new(mtm);
    unsafe {
        actions.addItemWithTitle_action_keyEquivalent(
            ns_string!("Quit PaperShift"),
            Some(sel!(terminate:)),
            ns_string!("q"),
        );
    }
    item.setSubmenu(Some(&actions));
    menu.addItem(&item);
    let edit_item = NSMenuItem::new(mtm);
    let edit = NSMenu::initWithTitle(NSMenu::alloc(mtm), ns_string!("Edit"));
    for (title, action, key) in [
        ("Open Text Pad", sel!(openText:), "n"),
        ("Undo", sel!(undo:), "z"),
        ("Redo", sel!(redo:), "Z"),
        ("Cut", sel!(cut:), "x"),
        ("Copy", sel!(copy:), "c"),
        ("Paste", sel!(paste:), "v"),
        ("Select All", sel!(selectAll:), "a"),
    ] {
        unsafe {
            edit.addItemWithTitle_action_keyEquivalent(&string(title), Some(action), &string(key));
        }
    }
    edit_item.setSubmenu(Some(&edit));
    menu.addItem(&edit_item);
    app.setMainMenu(Some(&menu));
    let frame = rect(0., 0., 654., 382.);
    let window = unsafe {
        let w = NSWindow::initWithContentRect_styleMask_backing_defer(
            NSWindow::alloc(mtm),
            frame,
            NSWindowStyleMask::Titled
                | NSWindowStyleMask::Closable
                | NSWindowStyleMask::Miniaturizable,
            NSBackingStoreType::Buffered,
            false,
        );
        w.setReleasedWhenClosed(false);
        w
    };
    let view = Converter::alloc(mtm).set_ivars(State::default());
    let view: Retained<Converter> = unsafe { msg_send![super(view),initWithFrame:frame] };
    view.setup();
    app.setDelegate(Some(ProtocolObject::from_ref(&*view)));
    window.setDelegate(Some(ProtocolObject::from_ref(&*view)));
    window.setTitle(ns_string!("PaperShift"));
    window.setContentView(Some(&view));
    window.center();
    window.makeKeyAndOrderFront(None);
    app.run();
}
