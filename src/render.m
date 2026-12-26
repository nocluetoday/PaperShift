// Narrow bridge to AppKit and WebKit. They require their own main run loop.
// Run in a private helper so a malformed document cannot take down the UI.
#import <AppKit/AppKit.h>
#import <WebKit/WebKit.h>
#import <PDFKit/PDFKit.h>

static BOOL printPDF(NSURL *input, NSURL *output, CGFloat width, CGFloat height, CGFloat margin) {
    NSString *html = [NSString stringWithContentsOfURL:input encoding:NSUTF8StringEncoding error:nil];
    if (!html || width <= 2*margin || height <= 2*margin) return NO;
    WKWebViewConfiguration *config = [WKWebViewConfiguration new];
    config.websiteDataStore = WKWebsiteDataStore.nonPersistentDataStore;
    config.defaultWebpagePreferences.allowsContentJavaScript = NO;
    NSRect frame = NSMakeRect(0, 0, width, height);
    WKWebView *web = [[WKWebView alloc] initWithFrame:frame configuration:config];
    [web loadHTMLString:html baseURL:nil];
    NSDate *limit = [NSDate dateWithTimeIntervalSinceNow:35];
    do {
        [[NSRunLoop currentRunLoop] runUntilDate:[NSDate dateWithTimeIntervalSinceNow:0.02]];
        if (limit.timeIntervalSinceNow < 0) return NO;
    } while (web.loading || web.estimatedProgress < 1.0);

    // Flow text through fixed-height columns so WebKit keeps lines, tables
    // and page breaks intact. Capture one column per page without a printer.
    NSString *script = [NSString stringWithFormat:
        @"(()=>{const b=document.body; const s=b.style;"
        "s.margin='%gpx';s.zoom='0.75';s.width='%gpx';s.height='%gpx';"
        "s.columnWidth=s.width;s.columnFill='auto';s.columnGap='%gpx';"
        "return Math.ceil((b.scrollWidth+%g-0.5)/%g)})()",
        margin/0.75,(width-2*margin)/0.75,(height-2*margin)/0.75,2*margin/0.75,2*margin/0.75,width/0.75];
    __block NSInteger count = -1;
    [web evaluateJavaScript:script completionHandler:^(id value, NSError *err) {
        count = [value integerValue];
    }];
    while (count < 0 && limit.timeIntervalSinceNow > 0)
        [[NSRunLoop currentRunLoop] runUntilDate:[NSDate dateWithTimeIntervalSinceNow:0.01]];
    if (count < 1 || count > 2000) return NO;
    PDFDocument *result = [PDFDocument new];
    for (NSInteger i=0;i<count;i++) @autoreleasepool {
        WKPDFConfiguration *page = [WKPDFConfiguration new];
        page.rect = NSMakeRect(i*width, 0, width, height);
        __block BOOL done = NO;
        [web createPDFWithConfiguration:page completionHandler:^(NSData *data,NSError *error) {
            if (data) {
                PDFDocument *part = [[PDFDocument alloc] initWithData:data];
                if (part.pageCount == 1) [result insertPage:[part pageAtIndex:0] atIndex:i];
            }
            done = YES;
        }];
        while (!done && limit.timeIntervalSinceNow > 0)
            [[NSRunLoop currentRunLoop] runUntilDate:[NSDate dateWithTimeIntervalSinceNow:0.005]];
        if (result.pageCount != i+1) return NO;
    }
    return [result writeToURL:output];
}

int main(int argc, const char *argv[]) {
    @autoreleasepool {
        if (argc != 5 && argc != 8) return 2;
        [NSApplication sharedApplication];
        [NSApp setActivationPolicy:NSApplicationActivationPolicyProhibited];
        NSURL *input = [NSURL fileURLWithPath:@(argv[1])];
        NSURL *output = [NSURL fileURLWithPath:@(argv[2])];
        if (argc == 8) {
            return printPDF(input, output, atof(argv[5]), atof(argv[6]), atof(argv[7])) ? 0 : 1;
        }
        NSDictionary *types = @{@"html":NSHTMLTextDocumentType, @"rtf":NSRTFTextDocumentType,
            @"doc":NSDocFormatTextDocumentType, @"odt":NSOpenDocumentTextDocumentType};
        NSString *source = types[@(argv[3])], *target = types[@(argv[4])];
        if (!source || !target) return 2;
        NSData *data = [NSData dataWithContentsOfURL:input];
        if (!data) return 1;
        NSMutableDictionary *options = [@{NSDocumentTypeDocumentOption:source} mutableCopy];
        if ([source isEqualToString:NSHTMLTextDocumentType]) {
            options[NSCharacterEncodingDocumentOption] = @(NSUTF8StringEncoding);
        }
        NSDictionary *attributes;
        NSAttributedString *text = [[NSAttributedString alloc] initWithData:data options:options
            documentAttributes:&attributes error:nil];
        if (text.length == 0) return 1;
        NSMutableDictionary *out = [@{NSDocumentTypeDocumentAttribute:target} mutableCopy];
        if ([target isEqualToString:NSHTMLTextDocumentType])
            out[NSCharacterEncodingDocumentAttribute] = @(NSUTF8StringEncoding);
        NSData *result = [text dataFromRange:NSMakeRange(0, text.length) documentAttributes:out error:nil];
        return [result writeToURL:output atomically:YES] ? 0 : 1;
    }
}
