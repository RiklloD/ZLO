// A web page inside the window, drawn by macOS over the app's picture (the Rune app's `native_view/`). There is
// one, for the desk's Browser. WebKit is loaded with the first page, and leaves nothing on the disk.
#import <AppKit/AppKit.h>
#import <WebKit/WebKit.h>
#include <dlfcn.h>
#include "mac.h"

void *blood_mac_nswindow(uint64_t host);

@interface ZloPage : NSObject <WKNavigationDelegate, WKUIDelegate>
@property(nonatomic, strong) WKWebView *view;
@property(nonatomic) BOOL told;
@end

static ZloPage *page;
static NSArray<NSString *> *keys(void) { return @[ @"URL", @"title", @"loading", @"canGoBack", @"canGoForward" ]; }

static bool web(NSURL *url) { return [@[ @"http", @"https" ] containsObject:url.scheme.lowercaseString ?: @""]; }

@implementation ZloPage

// At most four times a second, however busy the page is.
- (void)observeValueForKeyPath:(NSString *)path ofObject:(id)object change:(NSDictionary *)change context:(void *)context {
  (void)path; (void)object; (void)change; (void)context;
  if (self.told) return;
  self.told = YES;
  dispatch_after(dispatch_time(DISPATCH_TIME_NOW, 250 * NSEC_PER_MSEC), dispatch_get_main_queue(), ^{ self.told = NO; zlo_mac_tell(@"page", nil); });
}

// Pages stay pages: what else a link names (a file, another app) is not followed from here.
- (void)webView:(WKWebView *)view decidePolicyForNavigationAction:(WKNavigationAction *)action decisionHandler:(void (^)(WKNavigationActionPolicy))decide {
  (void)view;
  NSURL *to = action.request.URL;
  decide(web(to) || [@[ @"about", @"blob", @"data" ] containsObject:to.scheme.lowercaseString ?: @""] ? WKNavigationActionPolicyAllow : WKNavigationActionPolicyCancel);
}

// A link that wants a window of its own opens here.
- (WKWebView *)webView:(WKWebView *)view createWebViewWithConfiguration:(WKWebViewConfiguration *)how forNavigationAction:(WKNavigationAction *)action windowFeatures:(WKWindowFeatures *)like {
  (void)how; (void)like;
  if (!action.targetFrame && web(action.request.URL)) [view loadRequest:action.request];
  return nil;
}

@end

static void end_page(void) {
  if (!page) return;
  for (NSString *key in keys()) [page.view removeObserver:page forKeyPath:key];
  [page.view stopLoading];
  [page.view removeFromSuperview];
  page = nil;
}

uint64_t zlo_mac_page_open(uint64_t host, const uint8_t *url, size_t url_len) {
  NSWindow *win = (__bridge NSWindow *)blood_mac_nswindow(host);
  NSURL *to = [NSURL URLWithString:zlo_mac_text(url, url_len)];
  if (!win || !web(to)) return 0;
  @autoreleasepool {
    if (page && page.view.window != win) end_page();
    if (!page) {
      if (!dlopen("/System/Library/Frameworks/WebKit.framework/WebKit", RTLD_LAZY)) return 0;
      WKWebViewConfiguration *how = [NSClassFromString(@"WKWebViewConfiguration") new];
      how.websiteDataStore = [NSClassFromString(@"WKWebsiteDataStore") nonPersistentDataStore];
      page = [ZloPage new];
      page.view = [[NSClassFromString(@"WKWebView") alloc] initWithFrame:NSZeroRect configuration:how];
      if (!page.view) { page = nil; return 0; }
      page.view.navigationDelegate = page;
      page.view.UIDelegate = page;
      page.view.allowsBackForwardNavigationGestures = YES;
      page.view.hidden = YES;
      for (NSString *key in keys()) [page.view addObserver:page forKeyPath:key options:0 context:NULL];
      [win.contentView addSubview:page.view positioned:NSWindowAbove relativeTo:nil];
    }
    [page.view loadRequest:[NSURLRequest requestWithURL:to]];
  }
  return 1;
}

// Points from the top left of the window, as the app has them.
uint64_t zlo_mac_page_place(uint64_t host, float x, float y, float w, float h, uint64_t shown) {
  NSWindow *win = (__bridge NSWindow *)blood_mac_nswindow(host);
  if (!page || !win) return 0;
  NSView *over = win.contentView;
  NSRect at = NSMakeRect(x, over.isFlipped ? y : over.bounds.size.height - y - h, w, h);
  bool show = shown && w > 1 && h > 1;
  if (show && !NSEqualRects(page.view.frame, at)) page.view.frame = at;
  if (page.view.hidden == show) {
    page.view.hidden = !show;
    // The keyboard goes back to the app when the page goes out of sight.
    if (!show && [win.firstResponder isKindOfClass:NSView.class] && [(NSView *)win.firstResponder isDescendantOf:page.view])
      for (NSView *v in over.subviews) if (v != page.view && v.acceptsFirstResponder) { [win makeFirstResponder:v]; break; }
  }
  return 1;
}

uint64_t zlo_mac_page_do(uint64_t what) {
  if (!page) return 0;
  switch (what) {
    case PAGE_BACK: [page.view goBack]; return 1;
    case PAGE_FORWARD: [page.view goForward]; return 1;
    case PAGE_RELOAD: [page.view reload]; return 1;
    case PAGE_STOP: [page.view stopLoading]; return 1;
    case PAGE_CLOSE: end_page(); return 1;
    default: return 0;
  }
}

// What it can do and does now, its address and its title: a line each.
int64_t zlo_mac_page_state(uint8_t *out, size_t cap) {
  if (!page) return 0;
  @autoreleasepool {
    WKWebView *v = page.view;
    int can = (v.canGoBack ? PAGE_CAN_BACK : 0) | (v.canGoForward ? PAGE_CAN_FORWARD : 0) | (v.isLoading ? PAGE_LOADING : 0);
    NSString *title = [v.title ?: @"" stringByReplacingOccurrencesOfString:@"\n" withString:@" "];
    if (title.length > 300) title = [title substringToIndex:300];
    return zlo_mac_give([NSString stringWithFormat:@"%d\n%@\n%@", can, v.URL.absoluteString ?: @"", title], out, cap);
  }
}
