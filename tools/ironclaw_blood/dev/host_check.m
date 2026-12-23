// Checks `host/host_mac.m` and `patches/0010-ui-mac-host.patch` in a window that is never shown, of an
// app that never comes forward and has no place in the Dock: where the traffic lights stand, what the
// menu bar holds, what a picked line and a right click become, what a double click on the title does.
// Built and run by `dev/host-check`.
#import <AppKit/AppKit.h>
#import <objc/runtime.h>
#include "ui_abi.h"
#include "window.h"
int32_t zlo_wake_pipe(int32_t ends[2]);
void *blood_mac_nswindow(uint64_t host);

static int bad;
#define CHECK(what, ok) do { bool good = (ok); bad += !good; printf("%s %s\n", good ? "ok    " : "WRONG ", what); } while (0)

// Nothing of this may reach the person's screen.
static int came; // how often something wanted to come forward
static void nothing(id self, SEL op, void *arg) { (void)self; (void)op; (void)arg; came++; }
static void quiet_policy(void) {
  Method m = class_getInstanceMethod(NSApplication.class, @selector(setActivationPolicy:));
  BOOL (*was)(id, SEL, NSApplicationActivationPolicy) = (void *)method_getImplementation(m);
  method_setImplementation(m, imp_implementationWithBlock(^BOOL(id app, NSApplicationActivationPolicy p) { (void)p; return was(app, @selector(setActivationPolicy:), NSApplicationActivationPolicyProhibited); }));
  method_setImplementation(class_getInstanceMethod(NSApplication.class, @selector(activateIgnoringOtherApps:)), (IMP)nothing);
  for (NSString *op in @[ @"makeKeyAndOrderFront:", @"orderFront:", @"orderFrontRegardless", @"miniaturize:" ])
    method_setImplementation(class_getInstanceMethod(NSWindow.class, NSSelectorFromString(op)), (IMP)nothing);
}

static bool lights_stand(NSWindow *win) {
  CGFloat x = 16;
  for (NSNumber *kind in @[ @(NSWindowCloseButton), @(NSWindowMiniaturizeButton), @(NSWindowZoomButton) ]) {
    NSButton *b = [win standardWindowButton:kind.unsignedIntegerValue];
    NSRect r = [b convertRect:b.bounds toView:nil];
    CGFloat top = win.frame.size.height - NSMaxY(r);
    if (kind.unsignedIntegerValue == NSWindowCloseButton && fabs(r.origin.x - x) > 0.5) return printf("       close at %g\n", r.origin.x), false;
    if (fabs(top - 17) > 0.5) return printf("       %g from the top\n", top), false;
  }
  return true;
}

static void settle(uint64_t host) {
  HostEvent ev[64];
  for (int i = 0; i < 5; i++) blood_ui_poll(host, 10, ev, 64);
}

static bool heard(uint64_t host, uint32_t kind, uint32_t mods, int32_t a) {
  HostEvent ev[64];
  for (int i = 0; i < 20; i++) {
    uint64_t n = blood_ui_poll(host, 10, ev, 64);
    for (uint64_t k = 0; k < n; k++) if (ev[k].kind == kind && ev[k].mods == mods && (a < 0 || ev[k].a == a)) return true;
  }
  return false;
}

static NSString *bar(void) {
  NSMutableString *all = [NSMutableString new];
  for (NSMenuItem *top in NSApp.mainMenu.itemArray) {
    [all appendFormat:@"[%@]", top == NSApp.mainMenu.itemArray.firstObject ? @"app" : top.submenu.title];
    for (NSMenuItem *i in top.submenu.itemArray) {
      if (i.isHidden || i.isAlternate) continue; // AppKit's own doubles, for the Globe key
      if (i.isSeparatorItem) { [all appendString:@" |"]; continue; }
      NSEventModifierFlags f = i.keyEquivalentModifierMask;
      [all appendFormat:@" %@", i.title];
      if (i.keyEquivalent.length) [all appendFormat:@" %@%@%@%@%@", f & NSEventModifierFlagControl ? @"^" : @"", f & NSEventModifierFlagOption ? @"~" : @"", f & NSEventModifierFlagShift ? @"$" : @"", f & NSEventModifierFlagCommand ? @"@" : @"", i.keyEquivalent];
      [all appendString:@","];
    }
    [all appendString:@"\n"];
  }
  return all;
}

static NSMenuItem *line(NSString *title) {
  for (NSMenuItem *top in NSApp.mainMenu.itemArray) for (NSMenuItem *i in top.submenu.itemArray) if ([i.title isEqualToString:title]) return i;
  return nil;
}

static void pick(NSString *title) {
  NSMenuItem *i = line(title);
  if (i) ((void (*)(id, SEL, id))[i.target methodForSelector:i.action])(i.target, i.action, i);
}

static void setting(NSString *does) {
  [NSUserDefaults.standardUserDefaults setVolatileDomain:@{ @"AppleActionOnDoubleClick" : does } forName:NSArgumentDomain];
}

int main(void) {
  @autoreleasepool {
    quiet_policy();
    int32_t ends[2];
    CHECK("the pipe opens and does not block", zlo_wake_pipe(ends) == 0 && read(ends[0], &(char){0}, 1) == -1 && errno == EAGAIN);
    const char *view = "View", *item = "Toggle Sidebar";
    zlo_window_begin((const uint8_t *)"zlo-blood", 9, (const uint8_t *)"", 0, ends[1]);
    zlo_window_menu((const uint8_t *)view, 4, (const uint8_t *)item, 14, 'b', 1);
    const char *model = "Model Picker…";
    zlo_window_menu((const uint8_t *)view, 4, (const uint8_t *)model, strlen(model), 'm', 3);
    CHECK("outside a bundle there are no notifications, and no harm", zlo_window_notes() == 0 && zlo_window_note((const uint8_t *)"t", 1, (const uint8_t *)"T", 1, (const uint8_t *)"B", 1, NULL, 0) == 0 && zlo_window_pressed((uint8_t[8]){0}, 8) == 0);
    float at[4];
    NSRect room = NSScreen.screens.firstObject.visibleFrame, full = NSScreen.screens.firstObject.frame;
    CHECK("a first launch fills the screen's free room", zlo_window_opening(NULL, 0, at, 4) == 1 && NSEqualRects(NSMakeRect(at[0], at[1], at[2], at[3]), room));
    float was[4] = {100, 60, 900, 600}, gone[4] = {90000, 60, 900, 600};
    CHECK("a later one stands where it was left", zlo_window_opening(was, 4, at, 4) == 1 && at[0] == 100 && at[1] == full.size.height - 660 && at[2] == 900);
    CHECK("but not on a screen that is gone", zlo_window_opening(gone, 4, at, 4) == 1 && NSEqualRects(NSMakeRect(at[0], at[1], at[2], at[3]), room));

    uint64_t host = blood_ui_open(1280, 820, (const uint8_t *)"ZLO", 3, UI_WINDOW_STANDARD | UI_WINDOW_START_HIDDEN);
    NSWindow *win = (__bridge NSWindow *)blood_mac_nswindow(host);
    CHECK("a window, not shown", win && !win.isVisible);
    CHECK("its frame is its content", NSEqualSizes(win.frame.size, NSMakeSize(1280, 820)));
    zlo_window_dress(host);
    settle(host);
    CHECK("the lights stand at 16, 17", lights_stand(win));
    [win setFrame:NSMakeRect(40, 40, 1000, 700) display:YES];
    settle(host);
    CHECK("after a resize too", lights_stand(win));
    win.title = @"Another";
    win.appearance = [NSAppearance appearanceNamed:NSAppearanceNameAqua];
    [win layoutIfNeeded];
    settle(host);
    CHECK("and after a new title and light", lights_stand(win));
    CHECK("the pipe rang", read(ends[0], &(char){0}, 1) == 1);

    printf("%s", bar().UTF8String);
    CHECK("one of each menu, in order", NSApp.mainMenu.numberOfItems == 4 && [[NSApp.mainMenu.itemArray valueForKeyPath:@"submenu.title"][1] isEqual:@"Edit"]);
    CHECK("the app menu's lines", line(@"About ZLO") && line(@"Services") && line(@"Hide ZLO") && line(@"Hide Others") && line(@"Show All") && line(@"Quit ZLO"));
    pick(@"Toggle Sidebar");
    CHECK("a picked line is its key", heard(host, 7, 1, 'b'));
    pick(@"Model Picker…");
    CHECK("one with Shift too", heard(host, 7, 3, 'm'));
    pick(@"Redo");
    CHECK("Redo is Shift, Command and Z", heard(host, 7, 3, 'z'));

    for (int up = 0; up < 2; up++) {
      [NSApp postEvent:[NSEvent mouseEventWithType:up ? NSEventTypeRightMouseUp : NSEventTypeRightMouseDown location:NSMakePoint(500, 300) modifierFlags:NSEventModifierFlagShift
                                         timestamp:0 windowNumber:win.windowNumber context:nil eventNumber:0 clickCount:1 pressure:1] atStart:NO];
      CHECK(up ? "and its release" : "a right press", heard(host, up ? 5 : 4, 1u << 16 | 2, 500 * 16));
    }
    // AppKit gives a left press to no window that is not shown, so the view gets it from here.
    NSEvent *(^left)(NSEventType, NSEventModifierFlags) = ^(NSEventType type, NSEventModifierFlags held) {
      return [NSEvent mouseEventWithType:type location:NSMakePoint(400, 200) modifierFlags:held timestamp:0 windowNumber:win.windowNumber context:nil eventNumber:0 clickCount:1 pressure:1];
    };
    NSView *picture = [win.contentView hitTest:NSMakePoint(400, 200)];
    [picture mouseDown:left(NSEventTypeLeftMouseDown, NSEventModifierFlagControl)];
    CHECK("Control and a click are a right press", heard(host, 4, 1u << 16, 400 * 16));
    [NSApp postEvent:left(NSEventTypeLeftMouseUp, 0) atStart:NO];
    CHECK("and its release", heard(host, 5, 1u << 16, 400 * 16));
    [picture mouseDown:left(NSEventTypeLeftMouseDown, NSEventModifierFlagShift)];
    CHECK("a plain press is the left button's", heard(host, 4, 2, 400 * 16));
    [NSApp postEvent:left(NSEventTypeLeftMouseUp, 0) atStart:NO];
    CHECK("and so is its release", heard(host, 5, 0, 400 * 16));
    NSView *under = [win.contentView hitTest:NSMakePoint(500, 690)];
    CHECK("the app's title bar is the app's", under && !under.mouseDownCanMoveWindow);

    came = 0;
    [NSApp.delegate applicationShouldHandleReopen:NSApp hasVisibleWindows:NO];
    CHECK("a click in the Dock brings the window back", came > 0);
    came = 0;
    CHECK("so does a press on a notification", zlo_window_raise(host, NULL, 0) == 1 && came > 0);

    NSRect before = win.frame;
    setting(@"None");
    zlo_window_act(host, ACT_TITLE_TWICE);
    CHECK("a double click does nothing where the person chose that", NSEqualRects(win.frame, before));
    setting(@"Maximize");
    zlo_window_act(host, ACT_TITLE_TWICE);
    settle(host);
    CHECK("and zooms otherwise", !NSEqualRects(win.frame, before) && lights_stand(win));
    CHECK("moving waits for a press", zlo_window_act(host, ACT_MOVE) == 0);

    uint64_t facts = zlo_window_facts(host);
    CHECK("the system tells its look and draws the frame", (facts & FACT_LOOK) && !(facts & FACT_FRAMED));
    CHECK("the red button closes and does not quit", [[win standardWindowButton:NSWindowCloseButton].target respondsToSelector:NSSelectorFromString(@"closeWindow:")] && !heard(host, 10, 0, -1));
    printf(bad ? "%d wrong\n" : "all as it should be\n", bad);
  }
  return bad != 0;
}
