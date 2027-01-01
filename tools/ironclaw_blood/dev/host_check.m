// Checks `host/host_mac.m` and `patches/0010-ui-mac-host.patch` in a window that is never shown, of an
// app that never comes forward and has no place in the Dock: where the traffic lights stand, what the
// menu bar holds, what a picked line and a right click become, what a double click on the title does.
// Built and run by `dev/host-check`.
#import <AppKit/AppKit.h>
#import <UserNotifications/UserNotifications.h>
#import <objc/runtime.h>
#include "ui_abi.h"
#include "window.h"
#include "mac.h"
#include <arpa/inet.h>
#include <pthread.h>
#include <sys/socket.h>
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

// ---- what only macOS has ----

static NSString *asked(int64_t n, const uint8_t *out) { return n > 0 ? [[NSString alloc] initWithBytes:out length:(NSUInteger)n encoding:NSUTF8StringEncoding] : @""; }

// The next event called `name` within a few seconds; the others are dropped.
static NSString *told(uint64_t host, NSString *name) {
  uint8_t out[16384];
  HostEvent ev[64];
  for (int i = 0; i < 400; i++) {
    blood_ui_poll(host, 10, ev, 64);
    for (int64_t n; (n = zlo_mac_event(out, sizeof out)) > 0;) {
      NSString *said = asked(n, out);
      if ([said hasPrefix:[name stringByAppendingString:@"\n"]]) return [said substringFromIndex:name.length + 1];
    }
  }
  return nil;
}

static void folders(void) {
  uint8_t out[16384];
  NSString *dir = [NSTemporaryDirectory() stringByAppendingPathComponent:[NSString stringWithFormat:@"zlo-host-check-%d", getpid()]];
  [NSFileManager.defaultManager createDirectoryAtPath:dir withIntermediateDirectories:YES attributes:nil error:nil];
  int64_t n = zlo_mac_folder_keep((const uint8_t *)dir.UTF8String, strlen(dir.UTF8String), out, sizeof out);
  NSData *mark = [NSData dataWithBytes:out length:n > 0 ? (NSUInteger)n : 0];
  CHECK("a folder leaves a bookmark", n > 0);
  NSArray *got = [asked(zlo_mac_folder_open(mark.bytes, mark.length, out, sizeof out), out) componentsSeparatedByString:@"\n"];
  CHECK("the bookmark opens the same folder, and is not stale", got.count == 3 && [[got[1] stringByResolvingSymlinksInPath] isEqual:dir.stringByResolvingSymlinksInPath] && ![got[2] length]);
  uint64_t handle = got.count ? strtoull([got[0] UTF8String], NULL, 10) : 0;
  NSString *hex = asked(zlo_mac_folder_pass(handle, out, sizeof out), out);
  NSMutableData *raw = [NSMutableData new];
  for (NSUInteger i = 0; i + 1 < hex.length; i += 2) { uint8_t b = (uint8_t)strtoul([hex substringWithRange:NSMakeRange(i, 2)].UTF8String, NULL, 16); [raw appendBytes:&b length:1]; }
  NSURL *there = raw.length ? [NSURL URLByResolvingBookmarkData:raw options:0 relativeToURL:nil bookmarkDataIsStale:NULL error:nil] : nil;
  CHECK("what the engine gets names it too", [there.path.stringByResolvingSymlinksInPath isEqual:dir.stringByResolvingSymlinksInPath]);
  CHECK("it is shut once", zlo_mac_folder_shut(handle) == 1 && zlo_mac_folder_shut(handle) == 0 && zlo_mac_folder_pass(handle, out, sizeof out) == 0);
  CHECK("rubbish opens nothing", zlo_mac_folder_open((const uint8_t *)"AAAA", 4, out, sizeof out) == 0);
  [NSFileManager.defaultManager removeItemAtPath:dir error:nil];
}

// A drag as AppKit hands it on, with a pasteboard of its own: the person's clipboard is not touched.
@interface Drag : NSObject
@property(nonatomic, strong) NSPasteboard *draggingPasteboard;
@property(nonatomic) NSDragOperation draggingSourceOperationMask;
@end
@implementation Drag
@end

static NSString *next(void) {
  static uint8_t out[16384];
  return asked(zlo_mac_event(out, sizeof out), out) ?: @"";
}

static void hands(uint64_t host, NSWindow *win) {
  while (next().length) {}
  CHECK("dropped files and pinches are heard", zlo_mac_hands(host, 0) == 1 && zlo_mac_hands(host, 0) == 1);
  NSView<NSDraggingDestination> *drop = nil;
  for (NSView *v in win.contentView.subviews) if ([v.registeredDraggedTypes containsObject:NSPasteboardTypeFileURL]) drop = (id)v;
  NSPoint mid = NSMakePoint(NSMidX(win.contentView.bounds), NSMidY(win.contentView.bounds));
  CHECK("the pointer goes through what lies there for a drag", drop && NSEqualRects(drop.frame, win.contentView.bounds) && [win.contentView hitTest:mid] != drop);
  Drag *drag = [Drag new];
  drag.draggingPasteboard = [NSPasteboard pasteboardWithUniqueName];
  drag.draggingSourceOperationMask = NSDragOperationCopy | NSDragOperationGeneric;
  [drag.draggingPasteboard writeObjects:@[ [NSURL fileURLWithPath:@"/tmp/a plan.txt"], [NSURL fileURLWithPath:@"/tmp/ü.png"] ]];
  CHECK("without a draft a drag is turned away", [drop draggingEntered:(id)drag] == NSDragOperationNone && !next().length);
  zlo_mac_hands(host, 1);
  CHECK("with one it is taken as a copy", [drop draggingEntered:(id)drag] == NSDragOperationCopy && [next() isEqual:@"drop-over\n1"]);
  [drop draggingExited:(id)drag];
  CHECK("one that goes away again says so", [next() isEqual:@"drop-over\n0"]);
  CHECK("the files come by their addresses", [drop performDragOperation:(id)drag] && [next() isEqual:@"drop-over\n0"] && [next() isEqual:@"drop\nfile:///tmp/a%20plan.txt\nfile:///tmp/u%CC%88.png\n"]);
  [drag.draggingPasteboard clearContents];
  [drag.draggingPasteboard writeObjects:@[ @"only words" ]];
  CHECK("words are no files", [drop draggingEntered:(id)drag] == NSDragOperationNone);
  [drag.draggingPasteboard releaseGlobally];
  // A trackpad's pinch as the window server writes it: a gesture (29) of the kind zoom (8), and how much.
  CGEventRef raw = CGEventCreate(NULL);
  CGEventSetType(raw, 29);
  CGEventSetIntegerValueField(raw, 110, 8);
  CGEventSetDoubleValueField(raw, 113, 0.125);
  CGEventSetIntegerValueField(raw, 132, 2);
  NSEvent *pinch = [NSEvent eventWithCGEvent:raw];
  CFRelease(raw);
  if (pinch.type == NSEventTypeMagnify) {
    [NSApp postEvent:pinch atStart:YES];
    settle(host);
    CHECK("a pinch says how much", [next() isEqual:@"pinch\n0.12500"]);
  } else printf("       no pinch could be made here (%lu)\n", (unsigned long)pinch.type);
}

// What a Japanese input method says while a word is typed, chosen and taken.
static void input_method(uint64_t host, NSWindow *win) {
  NSView<NSTextInputClient> *field = nil;
  for (NSView *v in win.contentView.subviews) if ([v conformsToProtocol:@protocol(NSTextInputClient)]) { field = (id)v; break; }
  settle(host);
  [field setMarkedText:@"か" selectedRange:NSMakeRange(1, 0) replacementRange:NSMakeRange(NSNotFound, 0)];
  CHECK("an input method's unfinished word is heard, by its bytes", field && heard(host, UI_EV_PREEDIT, 3, 3) && field.hasMarkedText);
  [field insertText:@"蚊" replacementRange:NSMakeRange(NSNotFound, 0)];
  HostEvent ev[64];
  bool typed = false;
  for (int i = 0; i < 20 && !typed; i++) for (uint64_t k = 0, n = blood_ui_poll(host, 10, ev, 64); k < n; k++) typed |= ev[k].kind == UI_EV_COMMIT && (ev[k].mods & UI_COMMIT_COMPOSED) && ev[k].b == 0x868A;
  CHECK("and the chosen one is typed", typed && !field.hasMarkedText);
  // ⌥U and then U on an American keyboard, in the words AppKit has for it.
  [field setMarkedText:@"¨" selectedRange:NSMakeRange(1, 0) replacementRange:NSMakeRange(NSNotFound, 0)];
  bool waits = heard(host, UI_EV_PREEDIT, 2, 2);
  [field insertText:@"ü" replacementRange:NSMakeRange(NSNotFound, 0)];
  int times = 0;
  for (int i = 0; i < 20; i++) for (uint64_t k = 0, n = blood_ui_poll(host, 10, ev, 64); k < n; k++) times += ev[k].kind == UI_EV_COMMIT && ev[k].b == 0xFC;
  CHECK("a dead key waits for its letter, and the two are typed once", waits && times == 1 && !field.hasMarkedText);
  UiImeCursor caret = {.x = 300, .y = 200, .w = 2, .h = 18};
  blood_ui_set_ime_cursor(host, &caret, 1);
  NSRect at = [field firstRectForCharacterRange:NSMakeRange(0, 0) actualRange:NULL];
  CHECK("the list of candidates stands at the caret", NSEqualRects(at, NSMakeRect(win.frame.origin.x + 300, NSMaxY(win.frame) - 200 - 18, 2, 18)));
  [field setMarkedText:@"" selectedRange:NSMakeRange(0, 0) replacementRange:NSMakeRange(NSNotFound, 0)];
  settle(host);
}

// Answers every request with a page that says which one it is.
static void *serve(void *arg) {
  int on = (int)(intptr_t)arg;
  for (;;) {
    int to = accept(on, NULL, NULL);
    if (to < 0) return NULL;
    char ask[2048] = {0}, path[64] = {0}, body[256], out[512];
    if (read(to, ask, sizeof ask - 1) > 0) sscanf(ask, "GET %63s", path);
    snprintf(body, sizeof body, "<title>Page %s</title><a href='/two'>two</a>", path);
    int n = snprintf(out, sizeof out, "HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nContent-Length: %zu\r\nConnection: close\r\n\r\n%s", strlen(body), body);
    write(to, out, (size_t)n);
    close(to);
  }
}

static NSArray<NSString *> *page_says(uint64_t host, NSString *title) {
  uint8_t out[16384];
  NSArray *now = @[];
  for (int i = 0; i < 40; i++) {
    if (!told(host, @"page")) break;
    now = [asked(zlo_mac_page_state(out, sizeof out), out) componentsSeparatedByString:@"\n"];
    if (now.count == 3 && [now[2] isEqual:title] && !([now[0] intValue] & PAGE_LOADING)) return now;
  }
  return now;
}

static void pages(uint64_t host, NSWindow *win) {
  struct sockaddr_in at = { .sin_family = AF_INET, .sin_addr.s_addr = htonl(INADDR_LOOPBACK) };
  socklen_t len = sizeof at;
  int on = socket(AF_INET, SOCK_STREAM, 0);
  bind(on, (struct sockaddr *)&at, sizeof at);
  listen(on, 8);
  getsockname(on, (struct sockaddr *)&at, &len);
  pthread_t t;
  pthread_create(&t, NULL, serve, (void *)(intptr_t)on);
  uint8_t out[1024];
  NSString *root = [NSString stringWithFormat:@"http://127.0.0.1:%d", ntohs(at.sin_port)];
  const char *file = "file:///etc/hosts";
  CHECK("no page, no words", zlo_mac_page_state(out, sizeof out) == 0 && zlo_mac_page_do(PAGE_RELOAD) == 0);
  CHECK("a file is no page", zlo_mac_page_open(host, (const uint8_t *)file, strlen(file)) == 0);
  NSString *one = [root stringByAppendingString:@"/one"], *two = [root stringByAppendingString:@"/two"];
  NSUInteger had = win.contentView.subviews.count;
  CHECK("a page opens", zlo_mac_page_open(host, (const uint8_t *)one.UTF8String, strlen(one.UTF8String)) == 1 && win.contentView.subviews.count == had + 1);
  NSArray *now = page_says(host, @"Page /one");
  CHECK("and says its address and title", now.count == 3 && [now[1] isEqual:one] && [now[2] isEqual:@"Page /one"] && !([now[0] intValue] & PAGE_CAN_BACK));
  zlo_mac_page_open(host, (const uint8_t *)two.UTF8String, strlen(two.UTF8String));
  now = page_says(host, @"Page /two");
  CHECK("the next one can go back", now.count == 3 && [now[2] isEqual:@"Page /two"] && ([now[0] intValue] & PAGE_CAN_BACK));
  zlo_mac_page_do(PAGE_BACK);
  now = page_says(host, @"Page /one");
  CHECK("and does", now.count == 3 && [now[2] isEqual:@"Page /one"] && ([now[0] intValue] & PAGE_CAN_FORWARD));
  NSView *view = win.contentView.subviews.lastObject;
  CHECK("it is hidden until it has a place", view.hidden);
  zlo_mac_page_place(host, 20, 100, 300, 400, 1);
  NSRect r = [win.contentView convertRect:view.frame toView:nil];
  CHECK("its place is counted from the top left", !view.hidden && r.origin.x == 20 && win.contentView.bounds.size.height - NSMaxY(r) == 100 && r.size.width == 300 && r.size.height == 400);
  zlo_mac_page_place(host, 20, 100, 300, 400, 0);
  CHECK("and goes out of sight", view.hidden);
  CHECK("closed, it is gone", zlo_mac_page_do(PAGE_CLOSE) == 1 && zlo_mac_page_state(out, sizeof out) == 0 && win.contentView.subviews.count == had);
  shutdown(on, SHUT_RDWR);
  close(on);
}

// A notification center that only writes down what it is told: macOS's own is never reached.
@interface Center : NSObject
@property(nonatomic, weak) id<UNUserNotificationCenterDelegate> delegate;
@property(nonatomic, strong) NSMutableArray<UNNotificationRequest *> *shown;
@property(nonatomic, strong) NSSet<UNNotificationCategory *> *categories;
@property(nonatomic) UNAuthorizationOptions wants;
@property(nonatomic) int times;
@end
@implementation Center
- (void)requestAuthorizationWithOptions:(UNAuthorizationOptions)o completionHandler:(void (^)(BOOL, NSError *))done { self.wants = o; self.times++; done(YES, nil); }
- (void)setNotificationCategories:(NSSet *)c { self.categories = c; }
- (void)addNotificationRequest:(UNNotificationRequest *)r withCompletionHandler:(void (^)(NSError *))done { (void)done; [self.shown addObject:r]; }
@end
// A press as the system hands it over: the response, its notification and its request in one.
@interface Press : NSObject
@property(nonatomic, copy) NSString *actionIdentifier, *identifier;
@end
@implementation Press
- (id)notification { return self; }
- (id)request { return self; }
@end

static void notifications(void) {
  static Center *center;
  center = [Center new];
  center.shown = [NSMutableArray new];
  Method known = class_getInstanceMethod(NSBundle.class, @selector(bundleIdentifier)), current = class_getClassMethod(UNUserNotificationCenter.class, @selector(currentNotificationCenter));
  IMP was = method_setImplementation(known, imp_implementationWithBlock(^NSString *(id b) { (void)b; return @"com.numoh.desktop"; }));
  method_setImplementation(current, imp_implementationWithBlock(^id(id c) { (void)c; return center; }));
  uint8_t out[256];
  CHECK("leave is asked for once: badge, sound and banner", zlo_window_notes() == 1 && zlo_window_notes() == 1 && center.times == 1 && center.wants == 7 && center.delegate);
  const char *title = "Studio wants to run a command", *body = "Look at site", *buttons = "Allow\nDeny";
  for (int i = 0; i < 2; i++) zlo_window_note((const uint8_t *)"gate:1", 6, (const uint8_t *)title, strlen(title), (const uint8_t *)body, strlen(body), i ? (const uint8_t *)buttons : NULL, i ? strlen(buttons) : 0);
  UNNotificationRequest *plain = center.shown.firstObject, *asks = center.shown.lastObject;
  CHECK("one is shown with its words", center.shown.count == 2 && [plain.content.title isEqual:@(title)] && [plain.content.body isEqual:@(body)] && !plain.trigger && !plain.content.categoryIdentifier.length);
  CHECK("the next of the same tag takes its place", [plain.identifier isEqual:@"gate:1"] && [asks.identifier isEqual:plain.identifier]);
  UNNotificationCategory *of = center.categories.anyObject;
  CHECK("its buttons come with it, in order", center.categories.count == 1 && [of.identifier isEqual:asks.content.categoryIdentifier] && [[of.actions valueForKey:@"title"] isEqual:(@[ @"Allow", @"Deny" ])] && [[of.actions valueForKey:@"identifier"] isEqual:(@[ @"0", @"1" ])]);
  Press *press = [Press new];
  press.identifier = @"gate:1";
  __block int done = 0;
  for (NSString *action in @[ UNNotificationDefaultActionIdentifier, UNNotificationDismissActionIdentifier, @"1" ]) {
    press.actionIdentifier = action;
    [center.delegate userNotificationCenter:(id)center didReceiveNotificationResponse:(id)press withCompletionHandler:^{ done++; }];
  }
  NSString *first = asked(zlo_window_pressed(out, sizeof out), out), *second = asked(zlo_window_pressed(out, sizeof out), out);
  CHECK("a press on it and on a button come back, putting it away does not", done == 3 && [first isEqual:@"gate:1\ndefault"] && [second isEqual:@"gate:1\n1"] && zlo_window_pressed(out, sizeof out) == 0);
  __block UNNotificationPresentationOptions over = 0;
  [center.delegate userNotificationCenter:(id)center willPresentNotification:(id)press withCompletionHandler:^(UNNotificationPresentationOptions o) { over = o; }];
  CHECK("it comes up while ZLO is in front, too", over == (UNNotificationPresentationOptionList | UNNotificationPresentationOptionBanner | UNNotificationPresentationOptionSound));
  method_setImplementation(known, was);
}

static NSEvent *dragged;
static void drag_with(id self, SEL op, NSEvent *e) { (void)self; (void)op; dragged = e; }

// The hand on the title bar: the window is handed to macOS with the press it began with.
static void title_bar(uint64_t host, NSWindow *win) {
  method_setImplementation(class_getInstanceMethod(NSWindow.class, @selector(performWindowDragWithEvent:)), (IMP)drag_with);
  __block NSUInteger held = 1;
  IMP was = method_setImplementation(class_getClassMethod(NSEvent.class, @selector(pressedMouseButtons)), imp_implementationWithBlock(^NSUInteger(id c) { (void)c; return held; }));
  for (int let_go = 0; let_go < 2; let_go++) {
    dragged = nil;
    held = !let_go;
    [NSApp postEvent:[NSEvent mouseEventWithType:NSEventTypeLeftMouseDown location:NSMakePoint(500, 690) modifierFlags:0 timestamp:0 windowNumber:win.windowNumber context:nil eventNumber:7 clickCount:1 pressure:1] atStart:NO];
    settle(host);
    uint64_t moved = zlo_window_act(host, ACT_MOVE);
    if (let_go) CHECK("a press that was let go moves nothing", !moved && !dragged);
    else CHECK("the window goes with the hand on its title bar, once, and the bar is let go", moved == 1 && dragged.type == NSEventTypeLeftMouseDown && dragged.window == win && heard(host, 5, 0, -1) && !zlo_window_act(host, ACT_MOVE));
  }
  method_setImplementation(class_getClassMethod(NSEvent.class, @selector(pressedMouseButtons)), was);
}

static void mac(uint64_t host, NSWindow *win) {
  uint8_t out[64];
  while (zlo_mac_event(out, sizeof out) > 0) {}
  zlo_mac_tell(@"first", @"a\nb");
  zlo_mac_tell(@"long", [@"" stringByPaddingToLength:100 withString:@"x" startingAtIndex:0]);
  zlo_mac_tell(@"last", nil);
  CHECK("events come in order, whole", [asked(zlo_mac_event(out, sizeof out), out) isEqual:@"first\na\nb"]);
  CHECK("one that does not fit is said to be lost, and the next is heard", [asked(zlo_mac_event(out, sizeof out), out) isEqual:@"lost\n"] && [asked(zlo_mac_event(out, sizeof out), out) isEqual:@"last\n"] && zlo_mac_event(out, sizeof out) == 0);
  printf("       permissions missing here: %llu\n", zlo_mac_lacks());
  CHECK("nothing missing, nothing asked", zlo_mac_lacks() <= 3 && zlo_mac_allow(0) == 0);
  folders();
  hands(host, win);
  input_method(host, win);
  CHECK("SnapShots are watched for, and no more", zlo_mac_snap_watch(1, 0, 0) == 1 && zlo_mac_snap_watch(0, 0, 0) == 1);
  uint64_t taken = zlo_mac_snap_watch(1, 's', 15);
  CHECK("with a shortcut too", taken == 1 && zlo_mac_snap_watch(1, 'q', 15) == 2);
  zlo_mac_snap_watch(0, 0, 0);
  pages(host, win);
  CHECK("the desktop shows through", zlo_mac_see_through(host) > 0 && !win.opaque);
  bool solid = false;
  for (NSView *v in win.contentView.subviews) if (!v.hidden && v.layer.opaque && v.layer.backgroundColor) solid = true;
  CHECK("and nothing solid lies under the picture", !solid);
}

int main(void) {
  @autoreleasepool {
    quiet_policy();
    int32_t ends[2];
    CHECK("the pipe opens and does not block", zlo_wake_pipe(ends) == 0 && read(ends[0], &(char){0}, 1) == -1 && errno == EAGAIN);
    const char *view = "View", *item = "Toggle Sidebar";
    zlo_window_begin((const uint8_t *)"zlo", 3, (const uint8_t *)"", 0, ends[1]);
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

    // AppKit gives a press to no window that is not shown, so the view gets it from here.
    NSEvent *(^left)(NSEventType, NSEventModifierFlags) = ^(NSEventType type, NSEventModifierFlags held) {
      return [NSEvent mouseEventWithType:type location:NSMakePoint(400, 200) modifierFlags:held timestamp:0 windowNumber:win.windowNumber context:nil eventNumber:0 clickCount:1 pressure:1];
    };
    NSView *picture = [win.contentView hitTest:NSMakePoint(400, 200)];
    NSEvent *(^right)(NSEventType) = ^(NSEventType type) {
      return [NSEvent mouseEventWithType:type location:NSMakePoint(500, 300) modifierFlags:NSEventModifierFlagShift timestamp:0 windowNumber:win.windowNumber context:nil eventNumber:0 clickCount:1 pressure:1];
    };
    [picture rightMouseDown:right(NSEventTypeRightMouseDown)];
    CHECK("a right press", heard(host, 4, 1u << 16 | 2, 500 * 16));
    [NSApp postEvent:right(NSEventTypeRightMouseUp) atStart:NO];
    CHECK("and its release", heard(host, 5, 1u << 16 | 2, 500 * 16));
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
    title_bar(host, win);
    notifications();

    uint64_t facts = zlo_window_facts(host);
    CHECK("the system tells its look and draws the frame", (facts & FACT_LOOK) && !(facts & FACT_FRAMED));
    CHECK("the red button closes and does not quit", [[win standardWindowButton:NSWindowCloseButton].target respondsToSelector:NSSelectorFromString(@"closeWindow:")] && !heard(host, 10, 0, -1));
    mac(host, win);
    printf(bad ? "%d wrong\n" : "all as it should be\n", bad);
  }
  return bad != 0;
}
