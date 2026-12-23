// macOS's two permissions for computer use, the window the desktop shows through, and the line of events the
// app's loop reads (the Rune app's `permissions.rs` and `backdrop.rs`).
#import <AppKit/AppKit.h>
#import <ApplicationServices/ApplicationServices.h>
#include <dlfcn.h>
#include "mac.h"
#include "window.h"

void *blood_mac_nswindow(uint64_t host);

NSString *zlo_mac_text(const uint8_t *bytes, size_t len) { return [[NSString alloc] initWithBytes:bytes length:len encoding:NSUTF8StringEncoding] ?: @""; }

int64_t zlo_mac_give(NSString *text, uint8_t *out, size_t cap) {
  NSData *bytes = [text dataUsingEncoding:NSUTF8StringEncoding];
  if (!bytes.length || bytes.length > cap) return 0;
  memcpy(out, bytes.bytes, bytes.length);
  return (int64_t)bytes.length;
}

bool zlo_mac_seen(void) {
  for (NSWindow *w in NSApp.windows) if (w.isVisible) return true;
  return false;
}

static NSMutableArray<NSString *> *events;
static NSObject *guard;

__attribute__((constructor)) static void ready(void) {
  events = [NSMutableArray new];
  guard = [NSObject new];
}

void zlo_mac_tell(NSString *what, NSString *rest) {
  @synchronized(guard) {
    if (events.count < 256) [events addObject:[NSString stringWithFormat:@"%@\n%@", what, rest ?: @""]];
  }
  zlo_window_ring();
}

int64_t zlo_mac_event(uint8_t *out, size_t cap) {
  @synchronized(guard) {
    NSString *first = events.firstObject;
    if (!first) return 0;
    [events removeObjectAtIndex:0];
    int64_t n = zlo_mac_give(first, out, cap);
    // One that does not fit is let go, or nothing behind it would ever be heard.
    return n ? n : zlo_mac_give(@"lost\n", out, cap);
  }
}

// The engine runs as ZLO's child, so macOS charges both to ZLO: what this process has is what it gets.
uint64_t zlo_mac_lacks(void) { return (AXIsProcessTrusted() ? 0 : LACKS_ACCESS) | (CGPreflightScreenCaptureAccess() ? 0 : LACKS_SCREEN); }

// Puts ZLO into each list, where the person only flips a switch, and opens System Settings at the first.
uint64_t zlo_mac_allow(uint64_t which) {
  if (!zlo_mac_seen()) return 0;
  @autoreleasepool {
    if (which & LACKS_ACCESS) AXIsProcessTrustedWithOptions((__bridge CFDictionaryRef) @{ (__bridge NSString *)kAXTrustedCheckOptionPrompt : @YES });
    if (which & LACKS_SCREEN) CGRequestScreenCaptureAccess();
    if (!which) return 0;
    NSString *list = which & LACKS_ACCESS ? @"Privacy_Accessibility" : which & LACKS_SCREEN ? @"Privacy_ScreenCapture" : @"Privacy_AllFiles";
    return [NSWorkspace.sharedWorkspace openURL:[NSURL URLWithString:[@"x-apple.systempreferences:com.apple.preference.security?" stringByAppendingString:list]]];
  }
}

// The window server blurs the desktop behind the window and adds no tint, so the app's own fills say how dark
// it reads. The call is private, but Terminal and winit have used it for years; a macOS without it leaves the
// window see-through and unblurred.
uint64_t zlo_mac_see_through(uint64_t host) {
  enum { BLUR = 80 };
  NSWindow *win = (__bridge NSWindow *)blood_mac_nswindow(host);
  if (!win) return 0;
  win.opaque = NO;
  win.backgroundColor = NSColor.clearColor;
  // Blood lays an opaque sheet under its picture.
  for (NSView *view in win.contentView.subviews) if (view.class == NSView.class && view.layer.opaque) view.hidden = YES;
  [win invalidateShadow];
  int (*connection)(void) = dlsym(RTLD_DEFAULT, "CGSMainConnectionID");
  int (*blur)(int, NSInteger, int64_t) = dlsym(RTLD_DEFAULT, "CGSSetWindowBackgroundBlurRadius");
  return connection && blur && blur(connection(), win.windowNumber, BLUR) == 0 ? 2 : 1;
}
