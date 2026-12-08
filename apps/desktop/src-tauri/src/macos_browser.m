// WKWebView-only tools. The bridge accepts single-use request nonces, never
// paths or commands from web pages. Request files are created by the main UI's
// Rust commands in a private, per-process directory and bound to one WebView.
#import <AppKit/AppKit.h>
#import <WebKit/WebKit.h>
#import <objc/runtime.h>
#import <time.h>
#import <unistd.h>
extern void latteBrowserSiteInfo(WKWebView *view, NSString *directory, BOOL includeIcon);
extern void latteBrowserSiteData(WKWebView *view, NSString *directory, NSString *query);

@interface LatteBrowserTools : NSObject <WKScriptMessageHandler>
@end

static NSString *toolsRoot(void) {
    return [NSTemporaryDirectory() stringByAppendingPathComponent:
        [NSString stringWithFormat:@"latte-work-browser-tools-%d", getpid()]];
}
// Use Foundation's version query instead of Clang's availability runtime,
// which Rust's release linker does not implicitly link for Objective-C objects.
static BOOL macOSAtLeast(NSInteger major) {
    NSOperatingSystemVersion version = {major, 0, 0};
    return [NSProcessInfo.processInfo isOperatingSystemAtLeastVersion:version];
}
static NSString *browserApplicationName(void) {
    // WKWebView's default macOS UA omits Version/Safari and freezes the
    // AppleWebKit token. Use the installed system Safari's compatibility
    // version rather than inventing a Chromium version or changing page APIs.
    NSURL *url = [NSWorkspace.sharedWorkspace URLForApplicationWithBundleIdentifier:@"com.apple.Safari"];
    NSString *version = url ? [[NSBundle bundleWithURL:url] objectForInfoDictionaryKey:@"CFBundleShortVersionString"] : nil;
    if (![version isKindOfClass:NSString.class] || version.length > 32 ||
        ![version rangeOfString:@"^[0-9]+(\\.[0-9]+){0,3}$" options:NSRegularExpressionSearch].length) {
        return nil;
    }
    return [NSString stringWithFormat:@"Version/%@ Safari/605.1.15", version];
}
static void finishTool(NSString *directory, NSDictionary *result) {
    NSData *data = [NSJSONSerialization dataWithJSONObject:result options:0 error:nil];
    [data writeToFile:[directory stringByAppendingPathComponent:@"result.json"] atomically:YES];
}
static char toolsInstalledKey;
static char sourceTrackerKey;
static char navProxyKey;
static char uiProxyKey;

static uint64_t currentUnixMicros(void) {
    struct timespec ts;
    if (clock_gettime(CLOCK_REALTIME, &ts) != 0) return 0;
    return (uint64_t)ts.tv_sec * 1000000ULL + (uint64_t)(ts.tv_nsec / 1000L);
}
static NSHashTable<WKWebView *> *liveBrowserWebViews(void) {
    static NSHashTable<WKWebView *> *table;
    static dispatch_once_t once;
    dispatch_once(&once, ^{
        table = [NSHashTable weakObjectsHashTable];
    });
    return table;
}
static WKWebView *findLiveBrowserWebView(NSString *viewId) {
    if (![viewId isKindOfClass:NSString.class] || !viewId.length) return nil;
    for (WKWebView *candidate in liveBrowserWebViews()) {
        NSString *candidateId = [NSString stringWithFormat:@"%llu",
            (unsigned long long)(uintptr_t)(__bridge void *)candidate];
        if ([candidateId isEqualToString:viewId]) {
            return candidate;
        }
    }
    return nil;
}
static BOOL extractHTTPOriginScopeAndSite(
    NSString *rawScheme,
    NSString *rawHost,
    NSNumber *explicitPort,
    NSString **outScope,
    NSString **outSite
) {
    NSString *scheme = rawScheme.lowercaseString;
    if ((![scheme isEqualToString:@"http"] && ![scheme isEqualToString:@"https"]) || !rawHost.length) {
        return NO;
    }
    NSString *host = rawHost.lowercaseString;
    if ([host containsString:@":"] && ![host hasPrefix:@"["]) {
        host = [NSString stringWithFormat:@"[%@]", host];
    }
    NSInteger port = explicitPort ? explicitPort.integerValue : 0;
    BOOL defaultPort = (port <= 0) ||
        ([scheme isEqualToString:@"http"] && port == 80) ||
        ([scheme isEqualToString:@"https"] && port == 443);
    NSString *authority = defaultPort
        ? host
        : [NSString stringWithFormat:@"%@:%ld", host, (long)port];
    NSString *scope = [NSString stringWithFormat:@"%@://%@", scheme, authority];
    if (scope.length > 512 || authority.length > 512) return NO;
    if (outScope) *outScope = scope;
    if (outSite) *outSite = authority;
    return YES;
}
static void extractURLScopeAndSite(NSURL *url, NSString **outScope, NSString **outSite) {
    if (url && ![url.absoluteString isEqualToString:@"about:blank"] &&
        extractHTTPOriginScopeAndSite(url.scheme, url.host, url.port, outScope, outSite)) {
        return;
    }
    if (outScope) *outScope = @"about:blank";
    if (outSite) *outSite = @"";
}
static void extractFrameScopeAndSite(WKFrameInfo *frame, NSString **outScope, NSString **outSite) {
    if (frame) {
        WKSecurityOrigin *sec = frame.securityOrigin;
        if (sec && extractHTTPOriginScopeAndSite(sec.protocol, sec.host, @(sec.port), outScope, outSite)) {
            return;
        }
        NSURL *frameURL = frame.request.URL;
        if (frameURL) {
            extractURLScopeAndSite(frameURL, outScope, outSite);
            return;
        }
    }
    if (outScope) *outScope = @"about:blank";
    if (outSite) *outSite = @"";
}
static BOOL isExternalCandidateURL(NSURL *url) {
    NSString *scheme = url.scheme.lowercaseString;
    if (!scheme.length) return NO;
    return ![scheme isEqualToString:@"http"] &&
           ![scheme isEqualToString:@"https"] &&
           ![scheme isEqualToString:@"about"] &&
           ![scheme isEqualToString:@"javascript"] &&
           ![scheme isEqualToString:@"data"] &&
           ![scheme isEqualToString:@"blob"];
}

@protocol LatteWKFrameInfoSPI <NSObject>
@optional
- (id<NSCopying>)_handle;
@end

@protocol LatteWKNavigationResponseSPI <NSObject>
@optional
- (WKFrameInfo *)_frame;
@end

@protocol LatteWKNavigationActionSPI <NSObject>
@optional
- (BOOL)_isRedirect;
@end

static id<NSCopying> frameHandleKey(WKFrameInfo *frame) {
    if (!frame || ![frame respondsToSelector:@selector(_handle)]) return nil;
    id handle = [(id<LatteWKFrameInfoSPI>)frame _handle];
    return [handle conformsToProtocol:@protocol(NSCopying)] ? (id<NSCopying>)handle : nil;
}
static BOOL isServerRedirectNavigationAction(WKNavigationAction *action) {
    if (!action) return NO;
    if ([action respondsToSelector:@selector(_isRedirect)]) {
        return [(id<LatteWKNavigationActionSPI>)action _isRedirect];
    }
    NSURLRequest *request = action.request;
    return [request valueForHTTPHeaderField:@"Accept"].length > 0 ||
           [request valueForHTTPHeaderField:@"User-Agent"].length > 0;
}

@interface LatteCapturedExternalSource : NSObject
@property(nonatomic, copy) NSString *url;
@property(nonatomic, copy) NSString *scope;
@property(nonatomic, copy) NSString *site;
@property(nonatomic) uint64_t startUs;
@property(nonatomic) uint64_t endUs;
@property(nonatomic) CFAbsoluteTime capturedAt;
@end
@implementation LatteCapturedExternalSource
@end

@interface LatteNavigationSourceTracker : NSObject
@property(nonatomic, strong) NSMutableDictionary<id<NSCopying>, NSURL *> *pendingRedirectsByFrame;
@property(nonatomic, strong) NSMutableArray<id<NSCopying>> *pendingFrameOrder;
@property(nonatomic, copy) id<NSCopying> mainFrameKey;
@property(nonatomic, strong) NSURL *fallbackMainRedirectURL;
@property(nonatomic, strong) NSMutableArray<NSURL *> *fallbackSubframeRedirectURLs;
@property(nonatomic, strong) NSMutableArray<LatteCapturedExternalSource *> *captures;
@property(nonatomic, weak) WKNavigationAction *lastAction;
@end
@implementation LatteNavigationSourceTracker
- (instancetype)init {
    if ((self = [super init])) {
        _pendingRedirectsByFrame = [NSMutableDictionary dictionary];
        _pendingFrameOrder = [NSMutableArray array];
        _fallbackSubframeRedirectURLs = [NSMutableArray array];
        _captures = [NSMutableArray array];
    }
    return self;
}
- (void)pruneExpiredCapturesAt:(CFAbsoluteTime)now {
    NSIndexSet *expired = [self.captures indexesOfObjectsPassingTest:^BOOL(LatteCapturedExternalSource *obj, NSUInteger idx, BOOL *stop) {
        (void)idx;
        (void)stop;
        return (now - obj.capturedAt) > 30.0;
    }];
    if (expired.count) [self.captures removeObjectsAtIndexes:expired];
}
- (void)recordFrameRedirectURL:(NSURL *)url forFrame:(WKFrameInfo *)frame {
    if (!url || !frame) return;
    id<NSCopying> key = frameHandleKey(frame);
    if (key) {
        if (frame.isMainFrame) self.mainFrameKey = key;
        [self.pendingFrameOrder removeObject:key];
        if (!self.pendingRedirectsByFrame[key] && self.pendingFrameOrder.count >= 256) {
            id<NSCopying> oldest = self.pendingFrameOrder.firstObject;
            if (oldest) {
                [self.pendingRedirectsByFrame removeObjectForKey:oldest];
                [self.pendingFrameOrder removeObjectAtIndex:0];
            }
        }
        self.pendingRedirectsByFrame[key] = url;
        [self.pendingFrameOrder addObject:key];
        return;
    }
    if (frame.isMainFrame) {
        self.fallbackMainRedirectURL = url;
    } else {
        if (self.fallbackSubframeRedirectURLs.count >= 16) {
            [self.fallbackSubframeRedirectURLs removeObjectAtIndex:0];
        }
        [self.fallbackSubframeRedirectURLs addObject:url];
    }
}
- (void)clearPendingRedirectForFrame:(WKFrameInfo *)frame {
    if (!frame) return;
    id<NSCopying> key = frameHandleKey(frame);
    if (key) {
        [self.pendingRedirectsByFrame removeObjectForKey:key];
        [self.pendingFrameOrder removeObject:key];
        return;
    }
    if (frame.isMainFrame) {
        self.fallbackMainRedirectURL = nil;
    }
}
- (void)noteNavigationResponse:(WKNavigationResponse *)response {
    WKFrameInfo *respFrame = [response respondsToSelector:@selector(_frame)]
        ? [(id<LatteWKNavigationResponseSPI>)response _frame]
        : nil;
    id<NSCopying> key = frameHandleKey(respFrame);
    if (key) {
        [self.pendingRedirectsByFrame removeObjectForKey:key];
        [self.pendingFrameOrder removeObject:key];
    }
    if (response.isForMainFrame) {
        [self clearMainRedirect];
        return;
    }
    NSURL *respURL = response.response.URL;
    if (!respURL || !self.fallbackSubframeRedirectURLs.count) return;
    NSUInteger idx = [self.fallbackSubframeRedirectURLs
        indexOfObjectWithOptions:NSEnumerationReverse
                     passingTest:^BOOL(NSURL *candidate, NSUInteger i, BOOL *stop) {
        (void)i;
        (void)stop;
        return [candidate isEqual:respURL];
    }];
    if (idx != NSNotFound) {
        [self.fallbackSubframeRedirectURLs removeObjectAtIndex:idx];
    }
}
- (void)clearMainRedirect {
    if (self.mainFrameKey) {
        [self.pendingRedirectsByFrame removeObjectForKey:self.mainFrameKey];
        [self.pendingFrameOrder removeObject:self.mainFrameKey];
    }
    self.fallbackMainRedirectURL = nil;
}
- (void)clearAllPendingRedirects {
    [self.pendingRedirectsByFrame removeAllObjects];
    [self.pendingFrameOrder removeAllObjects];
    self.fallbackMainRedirectURL = nil;
    [self.fallbackSubframeRedirectURLs removeAllObjects];
}
- (NSURL *)consumeRedirectForAction:(WKNavigationAction *)action
                  wasServerRedirect:(BOOL *)outWasRedirect {
    BOOL isRedirect = isServerRedirectNavigationAction(action);
    if (outWasRedirect) *outWasRedirect = isRedirect;
    WKFrameInfo *targetFrame = action.targetFrame;
    if (!targetFrame) return nil;
    id<NSCopying> key = frameHandleKey(targetFrame);
    if (!isRedirect) {
        [self clearPendingRedirectForFrame:targetFrame];
        return nil;
    }
    if (key) {
        NSURL *matched = self.pendingRedirectsByFrame[key];
        [self.pendingRedirectsByFrame removeObjectForKey:key];
        [self.pendingFrameOrder removeObject:key];
        return matched;
    }
    if (targetFrame.isMainFrame) {
        NSURL *url = self.fallbackMainRedirectURL;
        self.fallbackMainRedirectURL = nil;
        return url;
    }
    if (self.fallbackSubframeRedirectURLs.count == 1) {
        NSURL *url = self.fallbackSubframeRedirectURLs.firstObject;
        [self.fallbackSubframeRedirectURLs removeAllObjects];
        return url;
    }
    [self.fallbackSubframeRedirectURLs removeAllObjects];
    return nil;
}
- (LatteCapturedExternalSource *)beginCaptureForAction:(WKNavigationAction *)action
                                               startUs:(uint64_t)startUs {
    NSURL *url = action.request.URL;
    if (!isExternalCandidateURL(url)) return nil;
    if (action && self.lastAction == action && self.captures.lastObject) {
        return self.captures.lastObject;
    }
    self.lastAction = action;
    BOOL wasServerRedirect = NO;
    NSURL *redirectURL = [self consumeRedirectForAction:action wasServerRedirect:&wasServerRedirect];
    NSString *scope = nil;
    NSString *site = nil;
    if (redirectURL) {
        extractURLScopeAndSite(redirectURL, &scope, &site);
    } else if (wasServerRedirect) {
        scope = @"about:blank";
        site = @"";
    } else {
        extractFrameScopeAndSite(action.sourceFrame, &scope, &site);
    }
    CFAbsoluteTime now = CFAbsoluteTimeGetCurrent();
    [self pruneExpiredCapturesAt:now];
    if (self.captures.count >= 128) {
        [self.captures removeObjectAtIndex:0];
    }
    LatteCapturedExternalSource *entry = [LatteCapturedExternalSource new];
    entry.url = url.absoluteString ?: @"";
    entry.scope = scope ?: @"about:blank";
    entry.site = site ?: @"";
    entry.startUs = startUs;
    entry.endUs = UINT64_MAX;
    entry.capturedAt = now;
    [self.captures addObject:entry];
    return entry;
}
- (LatteCapturedExternalSource *)takeCapturedSourceForURL:(NSURL *)target
                                                   rawURL:(NSString *)rawURL
                                            triggeredAtUs:(NSNumber *)triggeredAtUs {
    [self pruneExpiredCapturesAt:CFAbsoluteTimeGetCurrent()];
    if (!self.captures.count || !triggeredAtUs) return nil;
    NSString *canonical = target.absoluteString ?: @"";
    BOOL (^matchesURL)(LatteCapturedExternalSource *) = ^BOOL(LatteCapturedExternalSource *entry) {
        return (rawURL.length && [entry.url isEqualToString:rawURL]) ||
               (canonical.length && [entry.url isEqualToString:canonical]);
    };
    uint64_t ts = triggeredAtUs.unsignedLongLongValue;
    NSMutableIndexSet *matched = [NSMutableIndexSet indexSet];
    for (NSUInteger i = 0; i < self.captures.count; i++) {
        LatteCapturedExternalSource *entry = self.captures[i];
        if (matchesURL(entry) && entry.startUs <= ts && ts <= entry.endUs) {
            [matched addIndex:i];
        }
    }
    if (matched.count == 1) {
        NSUInteger idx = matched.firstIndex;
        LatteCapturedExternalSource *entry = self.captures[idx];
        [self.captures removeObjectAtIndex:idx];
        return entry;
    }
    if (matched.count > 1) {
        [self.captures removeObjectsAtIndexes:matched];
    }
    return nil;
}
@end

static LatteNavigationSourceTracker *latteSourceTrackerForWebView(WKWebView *view, BOOL create) {
    if (!view) return nil;
    LatteNavigationSourceTracker *tracker = objc_getAssociatedObject(view, &sourceTrackerKey);
    if (!tracker && create) {
        tracker = [LatteNavigationSourceTracker new];
        objc_setAssociatedObject(view, &sourceTrackerKey, tracker, OBJC_ASSOCIATION_RETAIN_NONATOMIC);
    }
    return tracker;
}

@interface LatteNavigationDelegateProxy : NSObject <WKNavigationDelegate>
@property(nonatomic, weak) id<WKNavigationDelegate> target;
@property(nonatomic, strong) LatteNavigationSourceTracker *tracker;
- (instancetype)initWithTarget:(id<WKNavigationDelegate>)target
                       tracker:(LatteNavigationSourceTracker *)tracker;
@end
@implementation LatteNavigationDelegateProxy
- (instancetype)initWithTarget:(id<WKNavigationDelegate>)target
                       tracker:(LatteNavigationSourceTracker *)tracker {
    if ((self = [super init])) {
        _target = target;
        _tracker = tracker;
    }
    return self;
}
- (BOOL)respondsToSelector:(SEL)aSelector {
    if ([super respondsToSelector:aSelector]) return YES;
    id target = self.target;
    return target ? [target respondsToSelector:aSelector] : NO;
}
- (id)forwardingTargetForSelector:(SEL)aSelector {
    id target = self.target;
    if (target && [target respondsToSelector:aSelector]) return target;
    return [super forwardingTargetForSelector:aSelector];
}
- (void)webView:(WKWebView *)webView
    decidePolicyForNavigationAction:(WKNavigationAction *)navigationAction
                    decisionHandler:(void (^)(WKNavigationActionPolicy))decisionHandler {
    NSURL *url = navigationAction.request.URL;
    NSString *scheme = url.scheme.lowercaseString;
    WKFrameInfo *targetFrame = navigationAction.targetFrame;
    LatteCapturedExternalSource *captured = nil;
    if ([scheme isEqualToString:@"http"] || [scheme isEqualToString:@"https"]) {
        if (targetFrame != nil) {
            [self.tracker recordFrameRedirectURL:url forFrame:targetFrame];
        }
    } else if ([scheme isEqualToString:@"about"]) {
        if (targetFrame != nil) {
            [self.tracker clearPendingRedirectForFrame:targetFrame];
        }
    } else if (isExternalCandidateURL(url)) {
        captured = [self.tracker beginCaptureForAction:navigationAction startUs:currentUnixMicros()];
    }
    id<WKNavigationDelegate> target = self.target;
    if (target && [target respondsToSelector:@selector(webView:decidePolicyForNavigationAction:decisionHandler:)]) {
        [target webView:webView decidePolicyForNavigationAction:navigationAction decisionHandler:decisionHandler];
    } else {
        decisionHandler(WKNavigationActionPolicyAllow);
    }
    if (captured) {
        uint64_t endUs = currentUnixMicros();
        captured.endUs = endUs >= captured.startUs ? endUs : captured.startUs;
    }
}
- (void)webView:(WKWebView *)webView
    decidePolicyForNavigationResponse:(WKNavigationResponse *)navigationResponse
                      decisionHandler:(void (^)(WKNavigationResponsePolicy))decisionHandler {
    [self.tracker noteNavigationResponse:navigationResponse];
    id<WKNavigationDelegate> target = self.target;
    if (target && [target respondsToSelector:@selector(webView:decidePolicyForNavigationResponse:decisionHandler:)]) {
        [target webView:webView decidePolicyForNavigationResponse:navigationResponse decisionHandler:decisionHandler];
    } else {
        decisionHandler(WKNavigationResponsePolicyAllow);
    }
}
- (void)webView:(WKWebView *)webView didCommitNavigation:(WKNavigation *)navigation {
    [self.tracker clearAllPendingRedirects];
    id<WKNavigationDelegate> target = self.target;
    if (target && [target respondsToSelector:@selector(webView:didCommitNavigation:)]) {
        [target webView:webView didCommitNavigation:navigation];
    }
}
- (void)webView:(WKWebView *)webView didFinishNavigation:(WKNavigation *)navigation {
    [self.tracker clearMainRedirect];
    id<WKNavigationDelegate> target = self.target;
    if (target && [target respondsToSelector:@selector(webView:didFinishNavigation:)]) {
        [target webView:webView didFinishNavigation:navigation];
    }
}
- (void)webView:(WKWebView *)webView
    didFailProvisionalNavigation:(WKNavigation *)navigation
                       withError:(NSError *)error {
    [self.tracker clearMainRedirect];
    id<WKNavigationDelegate> target = self.target;
    if (target && [target respondsToSelector:@selector(webView:didFailProvisionalNavigation:withError:)]) {
        [target webView:webView didFailProvisionalNavigation:navigation withError:error];
    }
}
- (void)webView:(WKWebView *)webView
    didFailNavigation:(WKNavigation *)navigation
            withError:(NSError *)error {
    [self.tracker clearMainRedirect];
    id<WKNavigationDelegate> target = self.target;
    if (target && [target respondsToSelector:@selector(webView:didFailNavigation:withError:)]) {
        [target webView:webView didFailNavigation:navigation withError:error];
    }
}
@end

@interface LatteUIDelegateProxy : NSObject <WKUIDelegate>
@property(nonatomic, weak) id<WKUIDelegate> target;
@property(nonatomic, strong) LatteNavigationSourceTracker *tracker;
- (instancetype)initWithTarget:(id<WKUIDelegate>)target
                       tracker:(LatteNavigationSourceTracker *)tracker;
@end
@implementation LatteUIDelegateProxy
- (instancetype)initWithTarget:(id<WKUIDelegate>)target
                       tracker:(LatteNavigationSourceTracker *)tracker {
    if ((self = [super init])) {
        _target = target;
        _tracker = tracker;
    }
    return self;
}
- (BOOL)respondsToSelector:(SEL)aSelector {
    if ([super respondsToSelector:aSelector]) return YES;
    id target = self.target;
    return target ? [target respondsToSelector:aSelector] : NO;
}
- (id)forwardingTargetForSelector:(SEL)aSelector {
    id target = self.target;
    if (target && [target respondsToSelector:aSelector]) return target;
    return [super forwardingTargetForSelector:aSelector];
}
- (WKWebView *)webView:(WKWebView *)webView
    createWebViewWithConfiguration:(WKWebViewConfiguration *)configuration
               forNavigationAction:(WKNavigationAction *)navigationAction
                    windowFeatures:(WKWindowFeatures *)windowFeatures {
    NSURL *url = navigationAction.request.URL;
    LatteCapturedExternalSource *captured = nil;
    if (isExternalCandidateURL(url)) {
        captured = [self.tracker beginCaptureForAction:navigationAction startUs:currentUnixMicros()];
    }
    id<WKUIDelegate> target = self.target;
    WKWebView *created = nil;
    if (target && [target respondsToSelector:@selector(webView:createWebViewWithConfiguration:forNavigationAction:windowFeatures:)]) {
        created = [target webView:webView
            createWebViewWithConfiguration:configuration
                       forNavigationAction:navigationAction
                            windowFeatures:windowFeatures];
    }
    if (captured) {
        uint64_t endUs = currentUnixMicros();
        captured.endUs = endUs >= captured.startUs ? endUs : captured.startUs;
    }
    return created;
}
@end

static WKWebsiteDataStore *browserDataStore(void) {
    static WKWebsiteDataStore *store;
    static dispatch_once_t once;
    dispatch_once(&once, ^{
#pragma clang diagnostic push
#pragma clang diagnostic ignored "-Wunguarded-availability-new"
        if (macOSAtLeast(14)) store = [WKWebsiteDataStore dataStoreForIdentifier:
            [[NSUUID alloc] initWithUUIDString:@"9CFF5FA3-9459-4D90-94DB-EE907D324FB8"]];
#pragma clang diagnostic pop
        else store = WKWebsiteDataStore.nonPersistentDataStore;
    });
    return store;
}
static LatteBrowserTools *sharedBrowserTools(void) {
    static LatteBrowserTools *tools;
    static dispatch_once_t once;
    dispatch_once(&once, ^{ tools = [LatteBrowserTools new]; });
    return tools;
}
static NSURL *parseExternalAppURL(NSString *raw) {
    if (![raw isKindOfClass:NSString.class] || !raw.length || raw.length > 8192) return nil;
    NSURL *url = [NSURL URLWithString:raw];
    if (!url && macOSAtLeast(14)) {
#pragma clang diagnostic push
#pragma clang diagnostic ignored "-Wunguarded-availability-new"
        url = [NSURL URLWithString:raw encodingInvalidCharacters:YES];
#pragma clang diagnostic pop
    }
    return url.scheme.length ? url : nil;
}
static NSString *canonicalApplicationPath(NSURL *appURL) {
    if (!appURL) return nil;
    return appURL.filePathURL.standardizedURL.path ?: appURL.standardizedURL.path;
}
static NSString *applicationBundleIdentifier(NSURL *appURL) {
    if (!appURL) return @"";
    return [NSBundle bundleWithURL:appURL].bundleIdentifier ?: @"";
}
static NSURL *externalApplicationURL(NSURL *target, NSURL *selfBundleURL, NSString *selfBundleId) {
    if (!target) return nil;
    NSURL *appURL = [NSWorkspace.sharedWorkspace URLForApplicationToOpenURL:target];
    if (!appURL) return nil;
    NSString *appPath = canonicalApplicationPath(appURL);
    NSString *selfPath = canonicalApplicationPath(selfBundleURL);
    if (!appPath.length || (selfPath.length && [appPath isEqualToString:selfPath])) {
        return nil;
    }
    NSString *bundleId = applicationBundleIdentifier(appURL);
    if (bundleId.length && selfBundleId.length && [bundleId isEqualToString:selfBundleId]) {
        return nil;
    }
    return appURL;
}
static BOOL verifyExternalApplicationTarget(
    NSURL *resolvedAppURL,
    NSString *expectedPath,
    NSString *expectedBundleId,
    NSURL *selfBundleURL,
    NSString *selfBundleId
) {
    if (!resolvedAppURL ||
        ![expectedPath isKindOfClass:NSString.class] || !expectedPath.length ||
        ![expectedBundleId isKindOfClass:NSString.class]) {
        return NO;
    }
    NSString *selfPath = canonicalApplicationPath(selfBundleURL);
    if (selfPath.length && [expectedPath isEqualToString:selfPath]) return NO;
    if (selfBundleId.length && expectedBundleId.length && [expectedBundleId isEqualToString:selfBundleId]) return NO;
    NSString *resolvedPath = canonicalApplicationPath(resolvedAppURL);
    NSString *resolvedBundleId = applicationBundleIdentifier(resolvedAppURL);
    return resolvedPath.length &&
        [resolvedPath isEqualToString:expectedPath] &&
        [resolvedBundleId isEqualToString:expectedBundleId];
}
static NSString *externalApplicationName(NSURL *appURL, NSString *fallback) {
    NSString *display = appURL.path.length ? [NSFileManager.defaultManager displayNameAtPath:appURL.path] : nil;
    if ([display.lowercaseString hasSuffix:@".app"]) {
        display = [display substringToIndex:display.length - 4];
    }
    NSBundle *bundle = appURL ? [NSBundle bundleWithURL:appURL] : nil;
    NSString *name = display.length ? display
        : ([bundle.localizedInfoDictionary objectForKey:@"CFBundleDisplayName"]
        ?: [bundle objectForInfoDictionaryKey:@"CFBundleDisplayName"]
        ?: [bundle.localizedInfoDictionary objectForKey:@"CFBundleName"]
        ?: [bundle objectForInfoDictionaryKey:@"CFBundleName"]
        ?: [appURL.lastPathComponent stringByDeletingPathExtension]);
    if (![name isKindOfClass:NSString.class] || !name.length) name = fallback ?: @"";
    return name.length > 128 ? [name substringToIndex:128] : name;
}
@implementation LatteBrowserTools
- (void)userContentController:(WKUserContentController *)controller didReceiveScriptMessage:(WKScriptMessage *)message {
    (void)controller;
    if (![message.body isKindOfClass:NSString.class]) return;
    NSUUID *nonce = [[NSUUID alloc] initWithUUIDString:message.body];
    if (!nonce) return;
    NSString *directory = [toolsRoot() stringByAppendingPathComponent:nonce.UUIDString.lowercaseString];
    NSString *file = [directory stringByAppendingPathComponent:@"request.json"];
    NSDictionary *attrs = [NSFileManager.defaultManager attributesOfItemAtPath:file error:nil];
    if (!attrs || [attrs[NSFileSize] unsignedLongLongValue] > 32768) return;
    NSData *data = [NSData dataWithContentsOfFile:file];
    NSDictionary *request = data ? [NSJSONSerialization JSONObjectWithData:data options:0 error:nil] : nil;
    if (![request isKindOfClass:NSDictionary.class] ||
        ![request[@"view"] isEqualToString:[NSString stringWithFormat:@"%llu", (unsigned long long)(uintptr_t)(__bridge void *)message.webView]]) return;
    // Consume before any asynchronous operation. A web page cannot replay it.
    [NSFileManager.defaultManager removeItemAtPath:file error:nil];
    WKWebView *view = message.webView;
    NSString *operation = request[@"operation"];
    BOOL isExternalAppOp = [operation isEqualToString:@"resolve-app"] || [operation isEqualToString:@"open-app"];
    if (!isExternalAppOp && view.configuration.websiteDataStore != browserDataStore()) {
        finishTool(directory, @{@"error": @"浏览器操作无效"}); return;
    }
    if ([operation isEqualToString:@"site-data"]) {
        latteBrowserSiteData(view, directory, request[@"query"]);
    } else if ([operation isEqualToString:@"site-info"]) {
        latteBrowserSiteInfo(view, directory, [request[@"query"] isEqual:@"icon"]);
    } else if ([operation isEqualToString:@"find"]) {
        NSString *query = request[@"query"];
        if (![query isKindOfClass:NSString.class] || query.length > 512) {
            finishTool(directory, @{@"error": @"查找内容过长"}); return;
        }
        if (macOSAtLeast(11)) {
            // Clang cannot infer availability from the Foundation query above.
#pragma clang diagnostic push
#pragma clang diagnostic ignored "-Wunguarded-availability-new"
            WKFindConfiguration *config = [WKFindConfiguration new];
            config.backwards = [request[@"backwards"] boolValue];
            config.wraps = YES;
            config.caseSensitive = NO;
            [view findString:query withConfiguration:config completionHandler:^(WKFindResult *result) {
                finishTool(directory, @{@"found": @(result.matchFound)});
            }];
#pragma clang diagnostic pop
        } else finishTool(directory, @{@"error": @"页面查找需要 macOS 11 或更新版本"});
    } else if ([operation isEqualToString:@"clear"]) {
        [view.configuration.websiteDataStore removeDataOfTypes:WKWebsiteDataStore.allWebsiteDataTypes
            modifiedSince:[NSDate dateWithTimeIntervalSince1970:0] completionHandler:^{
                finishTool(directory, @{@"ok": @YES});
            }];
    } else if ([operation isEqualToString:@"capture"] || [operation isEqualToString:@"preview"]) {
        BOOL preview = [operation isEqualToString:@"preview"];
        if (view.bounds.size.width <= 0 || view.bounds.size.height <= 0 ||
            view.bounds.size.width > 4096 || view.bounds.size.height > 4096) {
            finishTool(directory, @{@"error": @"截图区域过大或不可见"}); return;
        }
        WKSnapshotConfiguration *config = [WKSnapshotConfiguration new];
        config.rect = view.bounds;
        config.snapshotWidth = @(preview ? MIN(view.bounds.size.width,
            2048 * MIN(1, view.bounds.size.width / view.bounds.size.height)) : view.bounds.size.width);
        [view takeSnapshotWithConfiguration:config completionHandler:^(NSImage *image, NSError *error) {
            if (error || !image) { finishTool(directory, @{@"error": @"网页截图失败"}); return; }
            CGImageRef cg = [image CGImageForProposedRect:NULL context:nil hints:nil];
            NSBitmapImageRep *bitmap = cg ? [[NSBitmapImageRep alloc] initWithCGImage:cg] : nil;
            NSData *imageData = [bitmap representationUsingType:preview ? NSBitmapImageFileTypeJPEG : NSBitmapImageFileTypePNG
                properties:preview ? @{NSImageCompressionFactor:@0.9} : @{}];
            if (!imageData || imageData.length > (preview ? 8 : 64) * 1024 * 1024 ||
                ![imageData writeToFile:[directory stringByAppendingPathComponent:preview ? @"preview.jpg" : @"capture.png"] atomically:YES]) {
                finishTool(directory, @{@"error": @"无法保存网页截图"}); return;
            }
            finishTool(directory, @{@"ok": @YES});
        }];
    } else if ([operation isEqualToString:@"resolve-app"]) {
        NSString *rawQuery = request[@"query"];
        NSString *rawURL = rawQuery;
        NSString *browserViewId = nil;
        NSNumber *triggeredAtUs = nil;
        if ([rawQuery isKindOfClass:NSString.class] && [rawQuery hasPrefix:@"{"]) {
            NSDictionary *payload = [NSJSONSerialization
                JSONObjectWithData:[rawQuery dataUsingEncoding:NSUTF8StringEncoding]
                           options:0
                             error:nil];
            if (![payload isKindOfClass:NSDictionary.class]) {
                finishTool(directory, @{@"error": @"外部应用链接无效"}); return;
            }
            rawURL = [payload[@"url"] isKindOfClass:NSString.class] ? payload[@"url"] : nil;
            browserViewId = [payload[@"browserView"] isKindOfClass:NSString.class] ? payload[@"browserView"] : nil;
            if ([payload[@"triggeredAtUs"] isKindOfClass:NSNumber.class]) {
                triggeredAtUs = payload[@"triggeredAtUs"];
            }
        }
        NSURL *target = parseExternalAppURL(rawURL);
        if (!target) {
            finishTool(directory, @{@"error": @"外部应用链接无效"}); return;
        }
        LatteCapturedExternalSource *capturedSource = nil;
        if (browserViewId.length) {
            WKWebView *browserView = findLiveBrowserWebView(browserViewId);
            LatteNavigationSourceTracker *tracker = latteSourceTrackerForWebView(browserView, NO);
            capturedSource = [tracker takeCapturedSourceForURL:target rawURL:rawURL triggeredAtUs:triggeredAtUs];
        }
        NSURL *appURL = externalApplicationURL(target, NSBundle.mainBundle.bundleURL, NSBundle.mainBundle.bundleIdentifier);
        NSString *appPath = canonicalApplicationPath(appURL);
        NSMutableDictionary *reply = [NSMutableDictionary dictionary];
        if (capturedSource) {
            reply[@"sourceFound"] = @YES;
            reply[@"sourceScope"] = capturedSource.scope ?: @"about:blank";
            reply[@"sourceSite"] = capturedSource.site ?: @"";
        }
        if (!appURL || !appPath.length) {
            reply[@"installed"] = @NO;
            finishTool(directory, reply); return;
        }
        reply[@"installed"] = @YES;
        reply[@"appName"] = externalApplicationName(appURL, target.scheme);
        reply[@"appPath"] = appPath;
        reply[@"bundleId"] = applicationBundleIdentifier(appURL);
        finishTool(directory, reply);
    } else if ([operation isEqualToString:@"open-app"]) {
        NSString *rawQuery = request[@"query"];
        NSDictionary *payload = [rawQuery isKindOfClass:NSString.class]
            ? [NSJSONSerialization JSONObjectWithData:[rawQuery dataUsingEncoding:NSUTF8StringEncoding] options:0 error:nil]
            : nil;
        if (![payload isKindOfClass:NSDictionary.class]) {
            finishTool(directory, @{@"error": @"外部应用确认参数无效"}); return;
        }
        NSURL *target = parseExternalAppURL(payload[@"url"]);
        if (!target) {
            finishTool(directory, @{@"error": @"外部应用链接无效"}); return;
        }
        NSURL *appURL = externalApplicationURL(target, NSBundle.mainBundle.bundleURL, NSBundle.mainBundle.bundleIdentifier);
        if (!appURL) {
            finishTool(directory, @{@"error": @"未安装可打开此链接的外部应用"}); return;
        }
        if (!verifyExternalApplicationTarget(
                appURL,
                payload[@"appPath"],
                payload[@"bundleId"],
                NSBundle.mainBundle.bundleURL,
                NSBundle.mainBundle.bundleIdentifier)) {
            finishTool(directory, @{@"error": @"外部应用处理程序已变化，请在页面中重新操作"}); return;
        }
        NSString *name = externalApplicationName(appURL, target.scheme);
        NSWorkspaceOpenConfiguration *openConfig = [NSWorkspaceOpenConfiguration configuration];
        openConfig.allowsRunningApplicationSubstitution = NO;
        [NSWorkspace.sharedWorkspace openURLs:@[target]
                         withApplicationAtURL:appURL
                                configuration:openConfig
                            completionHandler:^(NSRunningApplication *app, NSError *error) {
            dispatch_async(dispatch_get_main_queue(), ^{
                if (error || !app) {
                    finishTool(directory, @{@"error": @"无法打开外部应用"});
                } else {
                    finishTool(directory, @{@"opened": @YES, @"appName": name});
                }
            });
        }];
    } else finishTool(directory, @{@"error": @"浏览器操作无效"});
}
@end

@interface WKWebView (LatteBrowserConfiguration)
- (instancetype)latte_initWithFrame:(NSRect)frame configuration:(WKWebViewConfiguration *)configuration;
- (void)latte_setNavigationDelegate:(id<WKNavigationDelegate>)navigationDelegate;
- (void)latte_setUIDelegate:(id<WKUIDelegate>)UIDelegate;
@end
@implementation WKWebView (LatteBrowserConfiguration)
+ (void)load {
    method_exchangeImplementations(class_getInstanceMethod(self, @selector(initWithFrame:configuration:)),
        class_getInstanceMethod(self, @selector(latte_initWithFrame:configuration:)));
    method_exchangeImplementations(class_getInstanceMethod(self, @selector(setNavigationDelegate:)),
        class_getInstanceMethod(self, @selector(latte_setNavigationDelegate:)));
    method_exchangeImplementations(class_getInstanceMethod(self, @selector(setUIDelegate:)),
        class_getInstanceMethod(self, @selector(latte_setUIDelegate:)));
}
- (instancetype)latte_initWithFrame:(NSRect)frame configuration:(WKWebViewConfiguration *)configuration {
    // Only browser surfaces request incognito during construction. Keep the
    // workbench's default persistent data store completely separate.
    if (!configuration.websiteDataStore.persistent) {
        configuration.websiteDataStore = browserDataStore();
        NSString *applicationName = browserApplicationName();
        if (applicationName) configuration.applicationNameForUserAgent = applicationName;
    }
    if (configuration.userContentController &&
        !objc_getAssociatedObject(configuration.userContentController, &toolsInstalledKey)) {
        objc_setAssociatedObject(configuration.userContentController, &toolsInstalledKey, @YES, OBJC_ASSOCIATION_RETAIN_NONATOMIC);
        [configuration.userContentController addScriptMessageHandler:sharedBrowserTools() name:@"latteBrowserTools"];
    }
    WKWebView *instance = [self latte_initWithFrame:frame configuration:configuration];
    if (instance && instance.configuration.websiteDataStore == browserDataStore()) {
        [liveBrowserWebViews() addObject:instance];
        (void)latteSourceTrackerForWebView(instance, YES);
    }
    return instance;
}
- (void)latte_setNavigationDelegate:(id<WKNavigationDelegate>)navigationDelegate {
    if (self.configuration.websiteDataStore != browserDataStore()) {
        [self latte_setNavigationDelegate:navigationDelegate];
        return;
    }
    [liveBrowserWebViews() addObject:self];
    if (!navigationDelegate) {
        objc_setAssociatedObject(self, &navProxyKey, nil, OBJC_ASSOCIATION_RETAIN_NONATOMIC);
        [self latte_setNavigationDelegate:nil];
        return;
    }
    if ([navigationDelegate isKindOfClass:LatteNavigationDelegateProxy.class]) {
        [self latte_setNavigationDelegate:navigationDelegate];
        return;
    }
    LatteNavigationSourceTracker *tracker = latteSourceTrackerForWebView(self, YES);
    LatteNavigationDelegateProxy *proxy =
        [[LatteNavigationDelegateProxy alloc] initWithTarget:navigationDelegate tracker:tracker];
    objc_setAssociatedObject(self, &navProxyKey, proxy, OBJC_ASSOCIATION_RETAIN_NONATOMIC);
    [self latte_setNavigationDelegate:proxy];
}
- (void)latte_setUIDelegate:(id<WKUIDelegate>)UIDelegate {
    if (self.configuration.websiteDataStore != browserDataStore()) {
        [self latte_setUIDelegate:UIDelegate];
        return;
    }
    [liveBrowserWebViews() addObject:self];
    if (!UIDelegate) {
        objc_setAssociatedObject(self, &uiProxyKey, nil, OBJC_ASSOCIATION_RETAIN_NONATOMIC);
        [self latte_setUIDelegate:nil];
        return;
    }
    if ([UIDelegate isKindOfClass:LatteUIDelegateProxy.class]) {
        [self latte_setUIDelegate:UIDelegate];
        return;
    }
    LatteNavigationSourceTracker *tracker = latteSourceTrackerForWebView(self, YES);
    LatteUIDelegateProxy *proxy =
        [[LatteUIDelegateProxy alloc] initWithTarget:UIDelegate tracker:tracker];
    objc_setAssociatedObject(self, &uiProxyKey, proxy, OBJC_ASSOCIATION_RETAIN_NONATOMIC);
    [self latte_setUIDelegate:proxy];
}
@end
