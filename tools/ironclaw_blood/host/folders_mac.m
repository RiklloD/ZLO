// Folders the person gave ZLO one at a time in macOS's own panel (the Rune app's `folder_access.rs`): each is
// kept as a security-scoped bookmark, opened again at launch, and handed on to the engine.
#import <AppKit/AppKit.h>
#include "mac.h"

void *blood_mac_nswindow(uint64_t host);

// The folders open now, by the number the app knows them by.
static NSMutableDictionary<NSNumber *, NSURL *> *open_urls;
static uint64_t last;

uint64_t zlo_mac_folder_ask(uint64_t host, const uint8_t *title, size_t title_len) {
  NSWindow *win = (__bridge NSWindow *)blood_mac_nswindow(host);
  if (!win || win.attachedSheet || !zlo_mac_seen()) return 0;
  @autoreleasepool {
    NSOpenPanel *panel = [NSOpenPanel openPanel];
    panel.canChooseFiles = NO;
    panel.canChooseDirectories = YES;
    panel.canCreateDirectories = YES;
    panel.message = zlo_mac_text(title, title_len);
    [panel beginSheetModalForWindow:win completionHandler:^(NSModalResponse answer) {
      if (answer == NSModalResponseOK && panel.URL.path) zlo_mac_tell(@"folder", panel.URL.path);
    }];
  }
  return 1;
}

static NSString *mark_of(NSURL *url) {
  return [[url bookmarkDataWithOptions:NSURLBookmarkCreationWithSecurityScope includingResourceValuesForKeys:nil relativeToURL:nil error:nil] base64EncodedStringWithOptions:0];
}

// The process must have access now, as it has right after the panel.
int64_t zlo_mac_folder_keep(const uint8_t *path, size_t path_len, uint8_t *out, size_t cap) {
  @autoreleasepool { return zlo_mac_give(mark_of([NSURL fileURLWithPath:zlo_mac_text(path, path_len) isDirectory:YES]), out, cap); }
}

// Its number, its path and, when macOS called the bookmark stale, a new one: a line each. No dialog and no
// volume is brought up for it.
int64_t zlo_mac_folder_open(const uint8_t *mark, size_t mark_len, uint8_t *out, size_t cap) {
  @autoreleasepool {
    NSData *data = [[NSData alloc] initWithBase64EncodedString:zlo_mac_text(mark, mark_len) options:0];
    if (!data) return 0;
    BOOL stale = NO;
    NSURL *url = [NSURL URLByResolvingBookmarkData:data options:NSURLBookmarkResolutionWithSecurityScope | NSURLBookmarkResolutionWithoutUI | NSURLBookmarkResolutionWithoutMounting
                                     relativeToURL:nil bookmarkDataIsStale:&stale error:nil];
    if (!url.path || ![url startAccessingSecurityScopedResource]) return 0;
    int64_t n = zlo_mac_give([NSString stringWithFormat:@"%llu\n%@\n%@", last + 1, url.path, stale ? mark_of(url) ?: @"" : @""], out, cap);
    if (!n) { [url stopAccessingSecurityScopedResource]; return 0; }
    if (!open_urls) open_urls = [NSMutableDictionary new];
    open_urls[@(++last)] = url;
    return n;
  }
}

uint64_t zlo_mac_folder_shut(uint64_t handle) {
  NSURL *url = open_urls[@(handle)];
  [url stopAccessingSecurityScopedResource];
  [open_urls removeObjectForKey:@(handle)];
  return url ? 1 : 0;
}

// A bookmark another process gets the same access from, in hex.
int64_t zlo_mac_folder_pass(uint64_t handle, uint8_t *out, size_t cap) {
  @autoreleasepool {
    NSData *data = [open_urls[@(handle)] bookmarkDataWithOptions:0 includingResourceValuesForKeys:nil relativeToURL:nil error:nil];
    if (!data.length || data.length * 2 > cap) return 0;
    const uint8_t *from = data.bytes;
    for (NSUInteger i = 0; i < data.length; i++) { out[2 * i] = "0123456789abcdef"[from[i] >> 4]; out[2 * i + 1] = "0123456789abcdef"[from[i] & 15]; }
    return (int64_t)data.length * 2;
  }
}
