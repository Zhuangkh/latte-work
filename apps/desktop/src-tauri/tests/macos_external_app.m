// Native external-application URL parsing, LaunchServices resolution, target-app binding,
// self-exclusion, >8 KiB nonce-bridge limits, and WKWebView 302 redirect behavior without
// opening windows or launching applications.
#import "../src/macos_browser.m"
#import <assert.h>

void latteBrowserSiteInfo(WKWebView *view, NSString *directory, BOOL includeIcon) {}
void latteBrowserSiteData(WKWebView *view, NSString *directory, NSString *query) {}

@interface ExternalAppTestMessage : NSObject
@property(nonatomic, copy) id body;
@property(nonatomic, strong) WKWebView *webView;
@end
@implementation ExternalAppTestMessage
@end

@interface RedirectNavigationProbe : NSObject <WKNavigationDelegate, WKUIDelegate>
@property(nonatomic, strong) NSMutableArray<NSString *> *observedURLs;
@property(nonatomic, strong) NSMutableArray<NSString *> *observedExternalURLs;
@property(nonatomic, strong) NSMutableDictionary<NSString *, NSNumber *> *triggerUsByURL;
@property(nonatomic) BOOL cancelledExternalRedirect;
@property(nonatomic) uint64_t firstExternalTriggerUs;
@end
@implementation RedirectNavigationProbe
- (instancetype)init {
    if ((self = [super init])) {
        _observedURLs = [NSMutableArray new];
        _observedExternalURLs = [NSMutableArray new];
        _triggerUsByURL = [NSMutableDictionary new];
    }
    return self;
}
- (void)recordExternalTriggerForURL:(NSURL *)url {
    uint64_t nowUs = currentUnixMicros();
    if (!self.firstExternalTriggerUs) {
        self.firstExternalTriggerUs = nowUs;
    }
    NSString *raw = url.absoluteString ?: @"";
    if (raw.length && !self.triggerUsByURL[raw]) {
        self.triggerUsByURL[raw] = @(nowUs);
    }
    [self.observedExternalURLs addObject:raw];
}
- (void)webView:(WKWebView *)webView
    decidePolicyForNavigationAction:(WKNavigationAction *)navigationAction
                    decisionHandler:(void (^)(WKNavigationActionPolicy))decisionHandler {
    (void)webView;
    NSURL *url = navigationAction.request.URL;
    [self.observedURLs addObject:url.absoluteString ?: @""];
    if ([url.scheme isEqualToString:@"http"] || [url.scheme isEqualToString:@"https"]) {
        decisionHandler(WKNavigationActionPolicyAllow);
    } else {
        [self recordExternalTriggerForURL:url];
        self.cancelledExternalRedirect = YES;
        decisionHandler(WKNavigationActionPolicyCancel);
    }
}
- (WKWebView *)webView:(WKWebView *)webView
    createWebViewWithConfiguration:(WKWebViewConfiguration *)configuration
               forNavigationAction:(WKNavigationAction *)navigationAction
                    windowFeatures:(WKWindowFeatures *)windowFeatures {
    (void)webView;
    (void)configuration;
    (void)windowFeatures;
    NSURL *url = navigationAction.request.URL;
    [self.observedURLs addObject:url.absoluteString ?: @""];
    if (![url.scheme isEqualToString:@"http"] && ![url.scheme isEqualToString:@"https"]) {
        [self recordExternalTriggerForURL:url];
    }
    return nil;
}
@end

static WKWebView *makeBrowserSurface(RedirectNavigationProbe *probe) {
    WKWebViewConfiguration *browserConfig = [WKWebViewConfiguration new];
    browserConfig.websiteDataStore = WKWebsiteDataStore.nonPersistentDataStore;
    browserConfig.preferences.javaScriptCanOpenWindowsAutomatically = YES;
    WKWebView *browserView = [[WKWebView alloc] initWithFrame:NSMakeRect(0, 0, 64, 64) configuration:browserConfig];
    browserView.navigationDelegate = probe;
    browserView.UIDelegate = probe;
    return browserView;
}

static void waitForExternalCount(RedirectNavigationProbe *probe, NSUInteger expected) {
    NSDate *deadline = [NSDate dateWithTimeIntervalSinceNow:10.0];
    while (probe.observedExternalURLs.count < expected && deadline.timeIntervalSinceNow > 0) {
        [NSRunLoop.currentRunLoop runUntilDate:[NSDate dateWithTimeIntervalSinceNow:0.02]];
    }
    assert(probe.observedExternalURLs.count >= expected);
}

static NSDictionary *runBridge(LatteBrowserTools *tools, id view, NSString *operation, NSString *query) {
    NSString *nonce = NSUUID.UUID.UUIDString.lowercaseString;
    NSString *directory = [toolsRoot() stringByAppendingPathComponent:nonce];
    [NSFileManager.defaultManager createDirectoryAtPath:directory withIntermediateDirectories:YES attributes:nil error:nil];
    NSString *viewId = [NSString stringWithFormat:@"%llu", (unsigned long long)(uintptr_t)(__bridge void *)view];
    NSDictionary *packet = @{
        @"view": viewId,
        @"operation": operation,
        @"query": query,
        @"backwards": @NO,
    };
    NSData *packetBytes = [NSJSONSerialization dataWithJSONObject:packet options:0 error:nil];
    NSString *requestPath = [directory stringByAppendingPathComponent:@"request.json"];
    NSString *resultPath = [directory stringByAppendingPathComponent:@"result.json"];
    assert([packetBytes writeToFile:requestPath atomically:YES]);

    ExternalAppTestMessage *msg = [ExternalAppTestMessage new];
    msg.body = nonce;
    msg.webView = (WKWebView *)view;
    [tools userContentController:[WKUserContentController new] didReceiveScriptMessage:(WKScriptMessage *)msg];

    assert(![NSFileManager.defaultManager fileExistsAtPath:requestPath]);
    assert([NSFileManager.defaultManager fileExistsAtPath:resultPath]);
    NSDictionary *reply = [NSJSONSerialization JSONObjectWithData:[NSData dataWithContentsOfFile:resultPath] options:0 error:nil];

    // Replaying the consumed nonce must do nothing.
    [NSFileManager.defaultManager removeItemAtPath:resultPath error:nil];
    [tools userContentController:[WKUserContentController new] didReceiveScriptMessage:(WKScriptMessage *)msg];
    assert(![NSFileManager.defaultManager fileExistsAtPath:resultPath]);

    [NSFileManager.defaultManager removeItemAtPath:directory error:nil];
    return reply;
}

static NSDictionary *resolveSourceViaBridge(
    LatteBrowserTools *tools,
    WKWebView *bridgeView,
    WKWebView *browserView,
    NSString *targetURL,
    NSNumber *triggeredAtUs
) {
    NSString *browserViewId = [NSString stringWithFormat:@"%llu",
        (unsigned long long)(uintptr_t)(__bridge void *)browserView];
    NSMutableDictionary *payload = [@{
        @"url": targetURL,
        @"browserView": browserViewId,
    } mutableCopy];
    if (triggeredAtUs) payload[@"triggeredAtUs"] = triggeredAtUs;
    NSData *bytes = [NSJSONSerialization dataWithJSONObject:payload options:0 error:nil];
    NSString *query = [[NSString alloc] initWithData:bytes encoding:NSUTF8StringEncoding];
    return runBridge(tools, bridgeView, @"resolve-app", query);
}

int main(int argc, const char *argv[]) {
    @autoreleasepool {
        [NSApplication sharedApplication];
        assert(parseExternalAppURL(nil) == nil);
        assert(parseExternalAppURL(@"") == nil);
        assert(parseExternalAppURL(@"/Applications/Calculator.app") == nil);
        NSMutableString *oversized = [@"lark://applink.feishu.cn/open?" mutableCopy];
        while (oversized.length <= 8192) [oversized appendString:@"aaaaaaaa"];
        assert(parseExternalAppURL(oversized) == nil);

        NSURL *lark = parseExternalAppURL(@"lark://applink.feishu.cn/client/op/open?ticket=123");
        assert(lark != nil && [lark.scheme isEqualToString:@"lark"]);
        if (macOSAtLeast(14)) {
            NSURL *brackets = parseExternalAppURL(@"lark://client/open?extra=[1,2]&mode=a|b");
            assert(brackets != nil && [brackets.scheme isEqualToString:@"lark"]);
        }

        NSURL *unregistered = parseExternalAppURL(@"latte-unregistered-9cff5fa3://probe/path");
        assert(externalApplicationURL(unregistered, nil, nil) == nil);

        LatteBrowserTools *tools = sharedBrowserTools();
        NSObject *fakeView = [NSObject new];

        NSURL *httpsProbe = [NSURL URLWithString:@"https://example.com"];
        NSURL *browserApp = externalApplicationURL(httpsProbe, nil, nil);
        if (browserApp) {
            assert(externalApplicationURL(httpsProbe, browserApp, nil) == nil);
            NSString *browserPath = canonicalApplicationPath(browserApp);
            NSString *browserBundleId = applicationBundleIdentifier(browserApp);
            assert(browserPath.length > 0);
            if (browserBundleId.length) {
                assert(externalApplicationURL(httpsProbe, nil, browserBundleId) == nil);
            }
            NSString *resolvedName = externalApplicationName(browserApp, @"https");
            assert(resolvedName.length > 0 && ![resolvedName.lowercaseString hasSuffix:@".app"]);

            assert(verifyExternalApplicationTarget(browserApp, browserPath, browserBundleId, nil, nil));
            assert(!verifyExternalApplicationTarget(browserApp, @"/Applications/DifferentApp.app", browserBundleId, nil, nil));
            assert(!verifyExternalApplicationTarget(browserApp, browserPath, @"com.different.bundle", nil, nil));
            assert(!verifyExternalApplicationTarget(browserApp, @"", browserBundleId, nil, nil));
            assert(!verifyExternalApplicationTarget(browserApp, browserPath, browserBundleId, browserApp, nil));
            if (browserBundleId.length) {
                assert(!verifyExternalApplicationTarget(browserApp, browserPath, browserBundleId, nil, browserBundleId));
            }

            // resolve-app returns exact appPath and bundleId, and open-app rejects any mismatched handler before launching.
            NSDictionary *resolved = runBridge(tools, fakeView, @"resolve-app", @"https://example.com");
            assert([resolved[@"installed"] isEqual:@YES]);
            assert([resolved[@"appPath"] isEqualToString:browserPath]);
            assert([resolved[@"bundleId"] isEqualToString:browserBundleId]);

            NSData *mismatchedPathPayload = [NSJSONSerialization dataWithJSONObject:@{
                @"url": @"https://example.com",
                @"appPath": @"/Applications/TamperedHandler.app",
                @"bundleId": browserBundleId,
            } options:0 error:nil];
            NSDictionary *rejectedPath = runBridge(
                tools,
                fakeView,
                @"open-app",
                [[NSString alloc] initWithData:mismatchedPathPayload encoding:NSUTF8StringEncoding]
            );
            assert([rejectedPath[@"error"] isKindOfClass:NSString.class]);

            NSData *mismatchedBundlePayload = [NSJSONSerialization dataWithJSONObject:@{
                @"url": @"https://example.com",
                @"appPath": browserPath,
                @"bundleId": @"com.tampered.bundle",
            } options:0 error:nil];
            NSDictionary *rejectedBundle = runBridge(
                tools,
                fakeView,
                @"open-app",
                [[NSString alloc] initWithData:mismatchedBundlePayload encoding:NSUTF8StringEncoding]
            );
            assert([rejectedBundle[@"error"] isKindOfClass:NSString.class]);
        }

        NSURL *versionedBundle = [NSURL fileURLWithPath:@"/tmp/Demo Client 2.0.app"];
        assert([externalApplicationName(versionedBundle, @"demo") isEqualToString:@"Demo Client 2.0"]);

        // Persistent workbench WebViews must reject browser-data mutations while supporting external-app resolution.
        WKWebViewConfiguration *persistentConfig = [WKWebViewConfiguration new];
        persistentConfig.websiteDataStore = WKWebsiteDataStore.defaultDataStore;
        WKWebView *persistentView = [[WKWebView alloc] initWithFrame:NSMakeRect(0, 0, 16, 16) configuration:persistentConfig];
        assert(persistentView.configuration.websiteDataStore.persistent);
        NSDictionary *rejectedClear = runBridge(tools, persistentView, @"clear", @"");
        assert([rejectedClear[@"error"] isEqualToString:@"浏览器操作无效"]);

        // Verify LatteBrowserTools strictly crosses the legacy 8192-byte request.json limit (up to 32768 bytes).
        NSMutableString *longQuery = [@"latte-unregistered-9cff5fa3://sso/callback?payload=" mutableCopy];
        while (longQuery.length + 16 <= 8160) [longQuery appendString:@"0123456789abcdef"];
        assert(longQuery.length >= 8140 && longQuery.length <= 8192);
        NSString *viewId = [NSString stringWithFormat:@"%llu", (unsigned long long)(uintptr_t)(__bridge void *)persistentView];
        NSData *largePacketBytes = [NSJSONSerialization dataWithJSONObject:@{
            @"view": viewId,
            @"operation": @"resolve-app",
            @"query": longQuery,
            @"backwards": @NO,
        } options:0 error:nil];
        assert(largePacketBytes.length > 8192 && largePacketBytes.length <= 32768);
        NSDictionary *largeReply = runBridge(tools, persistentView, @"resolve-app", longQuery);
        assert([largeReply[@"installed"] isEqual:@NO]);

        // Exercise real WKWebViews across HTTP 302 redirects, cross-origin iframes, window.open, and race bracketing.
        if (argc > 2) {
            NSString *hostOrigin = [NSString stringWithUTF8String:argv[1]];
            NSString *iframeOrigin = [NSString stringWithUTF8String:argv[2]];
            NSString *peerOrigin = argc > 3 ? [NSString stringWithUTF8String:argv[3]] : nil;
            NSURL *hostURLParsed = [NSURL URLWithString:hostOrigin];
            NSURL *iframeURLParsed = [NSURL URLWithString:iframeOrigin];
            NSString *hostSite = [NSString stringWithFormat:@"%@:%@", hostURLParsed.host, hostURLParsed.port];
            NSString *iframeSite = [NSString stringWithFormat:@"%@:%@", iframeURLParsed.host, iframeURLParsed.port];
            assert(![hostSite isEqualToString:iframeSite]);
            NSMutableCharacterSet *queryParamAllowed = [NSCharacterSet.URLQueryAllowedCharacterSet mutableCopy];
            [queryParamAllowed removeCharactersInString:@"&=+"];
            NSString *encodedChild = [iframeOrigin
                stringByAddingPercentEncodingWithAllowedCharacters:queryParamAllowed];

            // 1. Uncommitted top-level HTTP 302 -> custom-scheme redirect attributes to the 302 origin.
            {
                RedirectNavigationProbe *probe = [RedirectNavigationProbe new];
                WKWebView *browserView = makeBrowserSurface(probe);
                NSURL *redirectURL = [NSURL URLWithString:[hostOrigin stringByAppendingString:@"/sso-redirect?case=top-302"]];
                [browserView loadRequest:[NSURLRequest requestWithURL:redirectURL]];
                waitForExternalCount(probe, 1);
                assert(probe.cancelledExternalRedirect);
                assert([probe.observedURLs[0] hasPrefix:hostOrigin]);
                NSDictionary *reply = resolveSourceViaBridge(
                    tools, persistentView, browserView,
                    @"latte-unregistered-9cff5fa3://sso?case=top-302",
                    @(probe.firstExternalTriggerUs)
                );
                assert([reply[@"installed"] isEqual:@NO]);
                assert([reply[@"sourceFound"] isEqual:@YES]);
                assert([reply[@"sourceScope"] isEqualToString:hostOrigin]);
                assert([reply[@"sourceSite"] isEqualToString:hostSite]);
            }

            // 2. Committed cross-origin <iframe> setting window.location attributes to the iframe origin, not top host.
            {
                RedirectNavigationProbe *probe = [RedirectNavigationProbe new];
                WKWebView *browserView = makeBrowserSurface(probe);
                NSString *page = [NSString stringWithFormat:@"%@/host-iframe-location?child=%@", hostOrigin, encodedChild];
                [browserView loadRequest:[NSURLRequest requestWithURL:[NSURL URLWithString:page]]];
                waitForExternalCount(probe, 1);
                NSDictionary *reply = resolveSourceViaBridge(
                    tools, persistentView, browserView,
                    @"latte-unregistered-9cff5fa3://sso?case=iframe-location",
                    @(probe.firstExternalTriggerUs)
                );
                assert([reply[@"sourceFound"] isEqual:@YES]);
                assert([reply[@"sourceScope"] isEqualToString:iframeOrigin]);
                assert([reply[@"sourceSite"] isEqualToString:iframeSite]);
            }

            // 3. Cross-origin <iframe> calling window.open(...) and clicking <a target="_top"> both attribute to the iframe.
            {
                RedirectNavigationProbe *probe = [RedirectNavigationProbe new];
                WKWebView *browserView = makeBrowserSurface(probe);
                NSString *page = [NSString stringWithFormat:@"%@/host-iframe-popup-and-top?child=%@", hostOrigin, encodedChild];
                [browserView loadRequest:[NSURLRequest requestWithURL:[NSURL URLWithString:page]]];
                waitForExternalCount(probe, 2);
                NSDictionary *winOpenReply = resolveSourceViaBridge(
                    tools, persistentView, browserView,
                    @"latte-unregistered-9cff5fa3://sso?case=iframe-winopen",
                    probe.triggerUsByURL[@"latte-unregistered-9cff5fa3://sso?case=iframe-winopen"]
                );
                assert([winOpenReply[@"sourceFound"] isEqual:@YES]);
                assert([winOpenReply[@"sourceScope"] isEqualToString:iframeOrigin]);
                assert([winOpenReply[@"sourceSite"] isEqualToString:iframeSite]);

                NSDictionary *topReply = resolveSourceViaBridge(
                    tools, persistentView, browserView,
                    @"latte-unregistered-9cff5fa3://sso?case=iframe-top",
                    probe.triggerUsByURL[@"latte-unregistered-9cff5fa3://sso?case=iframe-top"]
                );
                assert([topReply[@"sourceFound"] isEqual:@YES]);
                assert([topReply[@"sourceScope"] isEqualToString:iframeOrigin]);
                assert([topReply[@"sourceSite"] isEqualToString:iframeSite]);
            }

            // 4. Cross-origin <iframe> HTTP 302 -> custom-scheme redirect attributes to the iframe's 302 origin.
            {
                RedirectNavigationProbe *probe = [RedirectNavigationProbe new];
                WKWebView *browserView = makeBrowserSurface(probe);
                NSString *page = [NSString stringWithFormat:@"%@/host-iframe-302?child=%@", hostOrigin, encodedChild];
                [browserView loadRequest:[NSURLRequest requestWithURL:[NSURL URLWithString:page]]];
                waitForExternalCount(probe, 1);
                NSDictionary *reply = resolveSourceViaBridge(
                    tools, persistentView, browserView,
                    @"latte-unregistered-9cff5fa3://sso?case=iframe-302",
                    @(probe.firstExternalTriggerUs)
                );
                assert([reply[@"sourceFound"] isEqual:@YES]);
                assert([reply[@"sourceScope"] isEqualToString:iframeOrigin]);
                assert([reply[@"sourceSite"] isEqualToString:iframeSite]);
            }

            // 5. Main frame alongside both passive and hanging cross-origin iframes still attributes main-frame clicks
            //    and main-frame-inserted hidden <iframe src="custom://..."> to the main frame, never the subframes.
            {
                RedirectNavigationProbe *probe = [RedirectNavigationProbe new];
                WKWebView *browserView = makeBrowserSurface(probe);
                NSString *page = [NSString stringWithFormat:@"%@/host-main-with-cross-iframes?child=%@", hostOrigin, encodedChild];
                [browserView loadRequest:[NSURLRequest requestWithURL:[NSURL URLWithString:page]]];
                waitForExternalCount(probe, 2);
                NSDictionary *clickReply = resolveSourceViaBridge(
                    tools, persistentView, browserView,
                    @"latte-unregistered-9cff5fa3://sso?case=main-after-iframe",
                    @(probe.firstExternalTriggerUs)
                );
                assert([clickReply[@"sourceFound"] isEqual:@YES]);
                assert([clickReply[@"sourceScope"] isEqualToString:hostOrigin]);
                assert([clickReply[@"sourceSite"] isEqualToString:hostSite]);

                NSDictionary *hiddenIframeReply = resolveSourceViaBridge(
                    tools, persistentView, browserView,
                    @"latte-unregistered-9cff5fa3://sso?case=main-hidden-iframe",
                    probe.triggerUsByURL[@"latte-unregistered-9cff5fa3://sso?case=main-hidden-iframe"]
                );
                assert([hiddenIframeReply[@"sourceFound"] isEqual:@YES]);
                assert([hiddenIframeReply[@"sourceScope"] isEqualToString:hostOrigin]);
                assert([hiddenIframeReply[@"sourceSite"] isEqualToString:hostSite]);
            }

            // 6. triggeredAtUs brackets the exact synchronous callback when a cross-origin iframe spams the same URL right after.
            {
                RedirectNavigationProbe *probe = [RedirectNavigationProbe new];
                WKWebView *browserView = makeBrowserSurface(probe);
                NSString *page = [NSString stringWithFormat:@"%@/host-race?child=%@", hostOrigin, encodedChild];
                [browserView loadRequest:[NSURLRequest requestWithURL:[NSURL URLWithString:page]]];
                waitForExternalCount(probe, 2);
                NSDictionary *raceReply = resolveSourceViaBridge(
                    tools, persistentView, browserView,
                    @"latte-unregistered-9cff5fa3://sso?case=same-url-race",
                    @(probe.firstExternalTriggerUs)
                );
                assert([raceReply[@"sourceFound"] isEqual:@YES]);
                assert([raceReply[@"sourceScope"] isEqualToString:hostOrigin]);
                assert([raceReply[@"sourceSite"] isEqualToString:hostSite]);
            }

            // 7. Concurrent cross-origin <iframe> 302 redirects correlate per frame handle even when slower/faster,
            //    200-OK, multi-hop, and hanging sibling subframes overlap in flight.
            if (peerOrigin.length) {
                NSURL *peerURLParsed = [NSURL URLWithString:peerOrigin];
                NSString *peerSite = [NSString stringWithFormat:@"%@:%@", peerURLParsed.host, peerURLParsed.port];
                assert(![peerSite isEqualToString:hostSite] && ![peerSite isEqualToString:iframeSite]);
                NSString *encodedPeer = [peerOrigin
                    stringByAddingPercentEncodingWithAllowedCharacters:queryParamAllowed];

                {
                    RedirectNavigationProbe *probe = [RedirectNavigationProbe new];
                    WKWebView *browserView = makeBrowserSurface(probe);
                    NSString *page = [NSString stringWithFormat:@"%@/host-concurrent-iframe-302?child=%@&peer=%@",
                        hostOrigin, encodedChild, encodedPeer];
                    [browserView loadRequest:[NSURLRequest requestWithURL:[NSURL URLWithString:page]]];
                    waitForExternalCount(probe, 2);

                    NSDictionary *slowReply = resolveSourceViaBridge(
                        tools, persistentView, browserView,
                        @"latte-unregistered-9cff5fa3://sso?case=concurrent-slow-302",
                        probe.triggerUsByURL[@"latte-unregistered-9cff5fa3://sso?case=concurrent-slow-302"]
                    );
                    assert([slowReply[@"sourceFound"] isEqual:@YES]);
                    assert([slowReply[@"sourceScope"] isEqualToString:iframeOrigin]);
                    assert([slowReply[@"sourceSite"] isEqualToString:iframeSite]);

                    NSDictionary *multihopReply = resolveSourceViaBridge(
                        tools, persistentView, browserView,
                        @"latte-unregistered-9cff5fa3://sso?case=concurrent-multihop-302",
                        probe.triggerUsByURL[@"latte-unregistered-9cff5fa3://sso?case=concurrent-multihop-302"]
                    );
                    assert([multihopReply[@"sourceFound"] isEqual:@YES]);
                    assert([multihopReply[@"sourceScope"] isEqualToString:peerOrigin]);
                    assert([multihopReply[@"sourceSite"] isEqualToString:peerSite]);
                }

                // 8. Committed cross-origin <iframe> navigating to a third-origin 302 redirect while a newer sibling
                //    subframe hangs still attributes strictly to that third origin.
                {
                    RedirectNavigationProbe *probe = [RedirectNavigationProbe new];
                    WKWebView *browserView = makeBrowserSurface(probe);
                    NSString *page = [NSString stringWithFormat:@"%@/host-committed-iframe-concurrent-302?child=%@&peer=%@",
                        hostOrigin, encodedChild, encodedPeer];
                    [browserView loadRequest:[NSURLRequest requestWithURL:[NSURL URLWithString:page]]];
                    waitForExternalCount(probe, 1);

                    NSDictionary *committed302Reply = resolveSourceViaBridge(
                        tools, persistentView, browserView,
                        @"latte-unregistered-9cff5fa3://sso?case=committed-iframe-302",
                        @(probe.firstExternalTriggerUs)
                    );
                    assert([committed302Reply[@"sourceFound"] isEqual:@YES]);
                    assert([committed302Reply[@"sourceScope"] isEqualToString:peerOrigin]);
                    assert([committed302Reply[@"sourceSite"] isEqualToString:peerSite]);
                }
            }

            // 9. Adjacent iframe captures outside [startUs, endUs] (even 1ms / 5ms apart) or ambiguous overlapping
            //    same-tick captures must fail closed (sourceFound == nil) rather than borrowing a neighbor's origin.
            {
                RedirectNavigationProbe *probe = [RedirectNavigationProbe new];
                WKWebView *browserView = makeBrowserSurface(probe);
                LatteNavigationSourceTracker *tracker = latteSourceTrackerForWebView(browserView, YES);
                NSString *sharedURL = @"latte-unregistered-9cff5fa3://sso?case=adjacent-iframe";
                CFAbsoluteTime now = CFAbsoluteTimeGetCurrent();

                LatteCapturedExternalSource *neighbor = [LatteCapturedExternalSource new];
                neighbor.url = sharedURL;
                neighbor.scope = iframeOrigin;
                neighbor.site = iframeSite;
                neighbor.startUs = 1005000ULL;
                neighbor.endUs = 1005010ULL;
                neighbor.capturedAt = now;
                [tracker.captures addObject:neighbor];

                // Request triggered 5ms earlier whose own entry was not present must NOT steal neighbor's origin.
                NSDictionary *missedBefore = resolveSourceViaBridge(
                    tools, persistentView, browserView, sharedURL, @(1000000ULL)
                );
                assert(missedBefore[@"sourceFound"] == nil);
                assert(missedBefore[@"sourceScope"] == nil);
                // Neighbor's own entry remains untouched until matched by its own bracket or expired.
                assert(tracker.captures.count == 1);

                // Request triggered 1us after neighbor ended must ALSO fail closed.
                NSDictionary *missedAfter = resolveSourceViaBridge(
                    tools, persistentView, browserView, sharedURL, @(1005011ULL)
                );
                assert(missedAfter[@"sourceFound"] == nil);
                assert(tracker.captures.count == 1);

                // Overlapping same-microsecond captures from two frames fail closed and purge both ambiguous entries.
                LatteCapturedExternalSource *colliding = [LatteCapturedExternalSource new];
                colliding.url = sharedURL;
                colliding.scope = hostOrigin;
                colliding.site = hostSite;
                colliding.startUs = 1005005ULL;
                colliding.endUs = 1005005ULL;
                colliding.capturedAt = now;
                [tracker.captures addObject:colliding];

                NSDictionary *ambiguousReply = resolveSourceViaBridge(
                    tools, persistentView, browserView, sharedURL, @(1005005ULL)
                );
                assert(ambiguousReply[@"sourceFound"] == nil);
                assert(tracker.captures.count == 0);
            }
        }

        printf("PASS: external app URL parsing, app-target binding, >8KiB bridge bounds, concurrent cross-origin iframe attribution and WKWebView 302 redirects\n");
    }
    return 0;
}
