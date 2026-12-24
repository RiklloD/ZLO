// The window service on macOS. Blood's own host (`pkg/ui/mac/shell_mac.m`) opens the window with a
// transparent title bar over the app's picture; this puts the rest where the Rune app has it: the
// traffic lights, moving the window by the app's own title bar, the menus, dark and light and
// reduced motion as the system has them, and the window where it was left. Main thread only.
#import <AppKit/AppKit.h>
#include <fcntl.h>
#include <unistd.h>
#include "window.h"

void *blood_mac_nswindow(uint64_t host);
uint64_t blood_ui_post_event(uint64_t host, uint64_t kind, uint64_t mods, int64_t a, int64_t b);
uint64_t blood_ui_set_visible(uint64_t host, uint64_t visible);

// HostEvent kinds and modifier bits of `pkg/ui/window/core.blood`.
enum { EV_UP = 5, EV_KEY = 7 };
enum { MOD_CMD = 1, MOD_SHIFT = 2, MOD_ALT = 4, MOD_CTRL = 8 };

// Where the first light stands from the window's top left: `traffic_lights` in the Rune app's main.rs.
static const CGFloat LIGHTS_X = 16, LIGHTS_Y = 17;

@interface ZloDesk : NSObject <NSMenuItemValidation>
@property(nonatomic) uint64_t host;
@property(nonatomic, weak) NSWindow *window;
@property(nonatomic, strong) NSEvent *down;
@property(nonatomic, strong) id monitor;
@property(nonatomic) BOOL placing;
@end

static ZloDesk *desk;
static int32_t wake_fd = -1;
static NSString *icon_path;
static NSMutableArray<NSArray *> *extra_items; // menu, title, key, mods

// Wakes the app's loop, which then reads the facts anew. A full pipe has a wake waiting already.
static void ring(void) {
  if (wake_fd >= 0) (void)!write(wake_fd, "", 1);
}
void zlo_window_ring(void) { ring(); }

static NSString *text(const uint8_t *bytes, size_t len) {
  return [[NSString alloc] initWithBytes:bytes length:len encoding:NSUTF8StringEncoding] ?: @"";
}

static NSWindow *window_of(uint64_t host) { return (__bridge NSWindow *)blood_mac_nswindow(host); }

// The app's name as macOS shows it elsewhere, for "Hide ...", "Quit ...".
static NSString *app_name(void) {
  for (NSString *key in @[ @"CFBundleDisplayName", @"CFBundleName" ]) {
    NSString *name = [NSBundle.mainBundle objectForInfoDictionaryKey:key];
    if ([name isKindOfClass:NSString.class] && name.length) return name;
  }
  return @"ZLO";
}

@implementation ZloDesk

// Something about the window or the system changed that the app may want to know.
- (void)changed:(NSNotification *)n { (void)n; ring(); }

- (void)observeValueForKeyPath:(NSString *)path ofObject:(id)object change:(NSDictionary *)change context:(void *)context {
  (void)path; (void)object; (void)change; (void)context;
  ring();
}

// AppKit lays its title bar out again on its own (a new title, a zoom, dark to light) and puts the
// buttons back; whenever it moves one of these views, they go to their spot again.
- (void)placeLights:(NSNotification *)n {
  (void)n;
  NSWindow *win = self.window;
  if (!win || self.placing || (win.styleMask & NSWindowStyleMaskFullScreen)) return;
  NSButton *close = [win standardWindowButton:NSWindowCloseButton], *mini = [win standardWindowButton:NSWindowMiniaturizeButton],
           *zoom = [win standardWindowButton:NSWindowZoomButton];
  NSView *bar = close.superview.superview;
  if (!mini || !zoom || !bar) return;
  self.placing = YES;
  CGFloat pitch = fabs(mini.frame.origin.x - close.frame.origin.x);
  NSRect frame = bar.frame;
  frame.size.height = close.frame.size.height + 2 * LIGHTS_Y;
  frame.origin.y = win.frame.size.height - frame.size.height;
  if (!NSEqualRects(bar.frame, frame)) bar.frame = frame;
  CGFloat x = LIGHTS_X;
  for (NSButton *b in @[ close, mini, zoom ]) {
    if (!NSEqualPoints(b.frame.origin, NSMakePoint(x, LIGHTS_Y))) [b setFrameOrigin:NSMakePoint(x, LIGHTS_Y)];
    x += pitch;
  }
  self.placing = NO;
}

// A menu item stands for a key: picking it is pressing that. The app hears it like any other key.
- (void)press:(NSMenuItem *)item {
  NSArray<NSNumber *> *key = item.representedObject;
  blood_ui_post_event(self.host, EV_KEY, key[1].unsignedIntValue, key[0].unsignedIntValue, 0);
}

- (BOOL)validateMenuItem:(NSMenuItem *)item { (void)item; return self.window.isVisible; }

// The red button and Close put the window away and leave ZLO running, as Mac apps do; the Dock
// brings it back (`patches/0010-ui-mac-host.patch`). Quitting is Quit's.
- (void)closeWindow:(id)sender { (void)sender; blood_ui_set_visible(self.host, 0); }

@end

static NSMenuItem *add(NSMenu *menu, NSString *title, SEL action, NSString *key, NSEventModifierFlags mods) {
  NSMenuItem *item = [menu addItemWithTitle:title action:action keyEquivalent:key];
  item.keyEquivalentModifierMask = mods;
  return item;
}

static NSMenu *menu_called(NSString *title) {
  for (NSMenuItem *top in NSApp.mainMenu.itemArray)
    if ([top.submenu.title isEqualToString:title]) return top.submenu;
  return nil;
}

static void stands_for(NSMenuItem *item, uint32_t key, uint32_t mods) {
  item.target = desk;
  item.action = @selector(press:);
  item.representedObject = @[ @(key), @(mods) ];
}

// The app menu, whole: Blood's has no About and no Services.
static void fill_app_menu(void) {
  NSMenu *menu = NSApp.mainMenu.itemArray.firstObject.submenu;
  NSMenuItem *quit = nil;
  for (NSMenuItem *item in menu.itemArray) if ([item.keyEquivalent isEqualToString:@"q"]) quit = item;
  if (!menu || !quit) return;
  id quit_target = quit.target;
  SEL quit_action = quit.action;
  [menu removeAllItems];
  NSString *name = app_name();
  NSEventModifierFlags cmd = NSEventModifierFlagCommand;
  add(menu, [@"About " stringByAppendingString:name], @selector(orderFrontStandardAboutPanel:), @"", 0);
  [menu addItem:NSMenuItem.separatorItem];
  NSMenu *services = [[NSMenu alloc] initWithTitle:@"Services"];
  add(menu, @"Services", nil, @"", 0).submenu = services;
  NSApp.servicesMenu = services;
  [menu addItem:NSMenuItem.separatorItem];
  add(menu, [@"Hide " stringByAppendingString:name], @selector(hide:), @"h", cmd);
  add(menu, @"Hide Others", @selector(hideOtherApplications:), @"h", cmd | NSEventModifierFlagOption);
  add(menu, @"Show All", @selector(unhideAllApplications:), @"", 0);
  [menu addItem:NSMenuItem.separatorItem];
  add(menu, [@"Quit " stringByAppendingString:name], quit_action, @"q", cmd).target = quit_target;
}

static void fill_menus(void) {
  fill_app_menu();
  // Blood leaves the Edit menu's keys to its fields; picked by hand they press the same keys.
  NSDictionary<NSString *, NSArray *> *edits = @{
    @"undo:" : @[ @"z", @(MOD_CMD) ], @"redo:" : @[ @"z", @(MOD_CMD | MOD_SHIFT) ], @"cut:" : @[ @"x", @(MOD_CMD) ],
    @"copy:" : @[ @"c", @(MOD_CMD) ], @"paste:" : @[ @"v", @(MOD_CMD) ], @"selectAll:" : @[ @"a", @(MOD_CMD) ],
  };
  for (NSMenuItem *item in menu_called(@"Edit").itemArray) {
    NSArray *key = item.action ? edits[NSStringFromSelector(item.action)] : nil;
    if (key) stands_for(item, [key[0] characterAtIndex:0], [key[1] unsignedIntValue]);
  }
  NSMutableDictionary<NSString *, NSNumber *> *at = [NSMutableDictionary new];
  for (NSArray *extra in extra_items) {
    NSMenu *menu = menu_called(extra[0]);
    if (!menu) continue;
    uint32_t key = [extra[2] unsignedIntValue], mods = [extra[3] unsignedIntValue];
    NSEventModifierFlags flags = (mods & MOD_CMD ? NSEventModifierFlagCommand : 0) | (mods & MOD_SHIFT ? NSEventModifierFlagShift : 0) |
                                 (mods & MOD_ALT ? NSEventModifierFlagOption : 0) | (mods & MOD_CTRL ? NSEventModifierFlagControl : 0);
    NSMenuItem *item = [[NSMenuItem alloc] initWithTitle:extra[1] action:nil keyEquivalent:[NSString stringWithFormat:@"%C", (unichar)key]];
    item.keyEquivalentModifierMask = flags;
    stands_for(item, key, mods);
    // Ahead of what the menu holds already, which keeps its place behind a line.
    NSInteger n = [at[extra[0]] integerValue];
    if (n == 0 && menu.numberOfItems) [menu insertItem:NSMenuItem.separatorItem atIndex:0];
    [menu insertItem:item atIndex:n];
    at[extra[0]] = @(n + 1);
  }
  NSMenu *window = menu_called(@"Window");
  for (NSMenuItem *item in window.itemArray) if (item.action == @selector(performClose:)) { item.target = desk; item.action = @selector(closeWindow:); }
  if (window) {
    [window addItem:NSMenuItem.separatorItem];
    add(window, @"Bring All to Front", @selector(arrangeInFront:), @"", 0);
  }
}

uint64_t zlo_window_begin(const uint8_t *id, size_t id_len, const uint8_t *icon, size_t icon_len, int32_t wake) {
  (void)id; (void)id_len; // macOS knows an app by its bundle
  wake_fd = wake;
  icon_path = text(icon, icon_len);
  return 1;
}

// Once the window is there; every later call finds its work done.
uint64_t zlo_window_dress(uint64_t host) {
  NSWindow *win = window_of(host);
  if (!win) return 0;
  if (desk && desk.host == host) return 1;
  @autoreleasepool {
    BOOL first = desk == nil;
    if (first) desk = [ZloDesk new];
    desk.host = host;
    desk.window = win;
    NSNotificationCenter *news = NSNotificationCenter.defaultCenter;
    if (first) {
      desk.monitor = [NSEvent addLocalMonitorForEventsMatchingMask:NSEventMaskLeftMouseDown handler:^NSEvent *(NSEvent *e) {
        desk.down = e;
        return e;
      }];
      [NSApp addObserver:desk forKeyPath:@"effectiveAppearance" options:0 context:NULL];
      [NSWorkspace.sharedWorkspace.notificationCenter addObserver:desk selector:@selector(changed:)
                                                             name:NSWorkspaceAccessibilityDisplayOptionsDidChangeNotification object:nil];
      // A program run outside a bundle has no icon of its own to show in the Dock.
      if (!NSBundle.mainBundle.bundleIdentifier && icon_path.length) {
        NSImage *icon = [[NSImage alloc] initWithContentsOfFile:icon_path];
        if (icon) NSApp.applicationIconImage = icon;
      }
      fill_menus();
    }
    for (NSNotificationName name in @[ NSWindowDidMoveNotification, NSWindowDidResizeNotification, NSWindowDidEnterFullScreenNotification, NSWindowDidExitFullScreenNotification, NSWindowDidChangeOcclusionStateNotification ])
      [news addObserver:desk selector:@selector(changed:) name:name object:win];
    NSButton *close = [win standardWindowButton:NSWindowCloseButton];
    close.target = desk;
    close.action = @selector(closeWindow:);
    NSView *bar = close.superview.superview;
    for (NSView *view in @[ bar ?: win.contentView, close, [win standardWindowButton:NSWindowMiniaturizeButton], [win standardWindowButton:NSWindowZoomButton] ]) {
      view.postsFrameChangedNotifications = YES;
      [news addObserver:desk selector:@selector(placeLights:) name:NSViewFrameDidChangeNotification object:view];
    }
    [news addObserver:desk selector:@selector(placeLights:) name:NSWindowDidExitFullScreenNotification object:win];
    [news addObserver:desk selector:@selector(placeLights:) name:NSWindowDidResizeNotification object:win];
    [desk placeLights:nil];
  }
  return 1;
}

uint64_t zlo_window_act(uint64_t host, uint64_t op) {
  NSWindow *win = window_of(host);
  if (!win) return 0;
  @autoreleasepool {
    if (op == ACT_TITLE_TWICE) {
      // System Settings, Desktop & Dock: "Double-click a window's title bar to".
      NSString *does = [NSUserDefaults.standardUserDefaults stringForKey:@"AppleActionOnDoubleClick"];
      if ([does isEqualToString:@"None"]) return 1;
      op = [does isEqualToString:@"Minimize"] ? ACT_MINIMISE : ACT_MAXIMISE;
    }
    switch (op) {
      case ACT_MOVE: {
        NSEvent *down = desk.down;
        desk.down = nil;
        if (!down || down.window != win || !(NSEvent.pressedMouseButtons & 1)) return 0;
        [win performWindowDragWithEvent:down];
        // The window server keeps the release to itself; without one the app's title bar would
        // stay pressed. It comes from outside the window, so nothing takes it for a click.
        blood_ui_post_event(host, EV_UP, 0, -16000, -16000);
        return 1;
      }
      case ACT_MINIMISE: [win miniaturize:nil]; return 1;
      case ACT_MAXIMISE: [win zoom:nil]; return 1;
      // The toolkit knows neither hand, and thinks the pointer never changed: it is given back here.
      case ACT_HELD: [NSCursor.closedHandCursor set]; return 1;
      case ACT_TO_HOLD: [NSCursor.openHandCursor set]; return 1;
      case ACT_HELD_NO_MORE: [NSCursor.arrowCursor set]; return 1;
      default: return 0; // its edges are the system's
    }
  }
}

// To the front, from the Dock, from behind or from where the red button put it.
uint64_t zlo_window_raise(uint64_t host, const uint8_t *token, size_t token_len) {
  (void)token; (void)token_len;
  NSWindow *win = window_of(host);
  if (!win) return 0;
  @autoreleasepool {
    if (win.miniaturized) [win deminiaturize:nil];
    blood_ui_set_visible(host, 1);
    [NSApp activateIgnoringOtherApps:YES];
    [win makeKeyAndOrderFront:nil];
  }
  return 1;
}

uint64_t zlo_window_facts(uint64_t host) {
  @autoreleasepool {
    // Of the system, so it can be asked before there is a window.
    NSAppearanceName look = [[NSApplication sharedApplication].effectiveAppearance bestMatchFromAppearancesWithNames:@[ NSAppearanceNameAqua, NSAppearanceNameDarkAqua ]];
    uint64_t facts = FACT_LOOK;
    if ([look isEqualToString:NSAppearanceNameDarkAqua]) facts |= FACT_DARK;
    if (NSWorkspace.sharedWorkspace.accessibilityDisplayShouldReduceMotion) facts |= FACT_REDUCED;
    if (NSWorkspace.sharedWorkspace.accessibilityDisplayShouldReduceTransparency) facts |= FACT_SOLID;
    NSWindow *win = host ? window_of(host) : nil;
    if (win.styleMask & NSWindowStyleMaskFullScreen) facts |= FACT_FULL_SCREEN;
    else if (win.isZoomed) facts |= FACT_MAXIMISED;
    return facts;
  }
}

// Before the window opens; `zlo_window_dress` puts them in.
uint64_t zlo_window_menu(const uint8_t *title, size_t title_len, const uint8_t *item, size_t item_len, uint32_t key, uint32_t mods) {
  if (!extra_items) extra_items = [NSMutableArray new];
  [extra_items addObject:@[ text(title, title_len), text(item, item_len), @(key), @(mods) ]];
  return 1;
}

// Frames are kept as the Rune app keeps them in window.json: from the top left of the screen with
// the menu bar, y growing down. AppKit's grow up from its bottom left.
static CGFloat primary_height(void) { return NSScreen.screens.firstObject.frame.size.height; }

uint64_t zlo_window_frame(uint64_t host, float *out, size_t out_len) {
  NSWindow *win = window_of(host);
  if (!win || out_len < 4 || !win.isVisible || (win.styleMask & NSWindowStyleMaskFullScreen)) return 0;
  NSRect f = win.frame;
  out[0] = (float)f.origin.x;
  out[1] = (float)(primary_height() - f.origin.y - f.size.height);
  out[2] = (float)f.size.width;
  out[3] = (float)f.size.height;
  return 1;
}

// Where the window opens, in AppKit's coordinates: where it was left, if a screen is still there,
// else over all of the first screen but the menu bar and the Dock.
uint64_t zlo_window_opening(const float *saved, size_t saved_len, float *out, size_t out_len) {
  NSArray<NSScreen *> *screens = NSScreen.screens;
  if (out_len < 4 || !screens.count) return 0;
  NSRect to = screens.firstObject.visibleFrame;
  if (saved_len >= 4) {
    NSRect was = NSMakeRect(saved[0], primary_height() - saved[1] - saved[3], saved[2], saved[3]);
    for (NSScreen *screen in screens) if (NSIntersectsRect(screen.frame, was)) { to = was; break; }
  }
  out[0] = (float)to.origin.x;
  out[1] = (float)to.origin.y;
  out[2] = (float)to.size.width;
  out[3] = (float)to.size.height;
  return 1;
}
