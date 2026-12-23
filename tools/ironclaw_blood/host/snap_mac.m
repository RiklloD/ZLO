// SnapShots (the Rune app's `snapshot/`): both Shift keys, or a shortcut of the person's choice, take a picture
// of the front window of another app, with its name, its title and what its buttons, fields and texts say.
#import <AppKit/AppKit.h>
#import <ApplicationServices/ApplicationServices.h>
#import <Carbon/Carbon.h>
#import <ImageIO/ImageIO.h>
#import <UniformTypeIdentifiers/UniformTypeIdentifiers.h>
#include "mac.h"

// ---- the trigger ----

static bool watching, held, due;
static id anywhere, here, front, behind;
static EventHotKeyRef combo;
static EventHandlerRef combo_hears;

// Both Shift keys are no shortcut the system could tell of, but which keys are down may be asked for freely.
static void look(void);

static void look_in(int ms) {
  if (due) return;
  due = true;
  dispatch_after(dispatch_time(DISPATCH_TIME_NOW, (int64_t)ms * NSEC_PER_MSEC), dispatch_get_main_queue(), ^{ due = false; look(); });
}

static void look(void) {
  if (!watching) return;
  CGEventFlags flags = CGEventSourceFlagsState(kCGEventSourceStateHIDSystemState);
  bool any = flags & kCGEventFlagMaskShift;
  bool both = any && ((flags & 6) == 6 || (CGEventSourceKeyState(kCGEventSourceStateHIDSystemState, kVK_Shift) && CGEventSourceKeyState(kCGEventSourceStateHIDSystemState, kVK_RightShift)));
  if (both && !held) zlo_mac_tell(@"snap-now", nil);
  held = both;
  // While one is down it looks twenty times a second. Else a change of the keys wakes it: anywhere with the
  // Accessibility permission, in front without it. Behind other apps without it there is only looking.
  if (any) look_in(50);
  else if (!NSApp.isActive && !AXIsProcessTrusted()) look_in(100);
}

static OSStatus combo_pressed(EventHandlerCallRef next, EventRef event, void *context) {
  (void)next; (void)context;
  EventHotKeyID id = { 0, 0 };
  GetEventParameter(event, kEventParamDirectObject, typeEventHotKeyID, NULL, sizeof(id), NULL, &id);
  if (id.signature != 'ZLOs') return eventNotHandledErr;
  zlo_mac_tell(@"snap-now", nil);
  return noErr;
}

// Watches, or stops. `key` 0 is no shortcut. 1: all is watched; 2: another app has that shortcut.
uint64_t zlo_mac_snap_watch(uint64_t on, uint32_t key, uint32_t mods) {
  if (anywhere) [NSEvent removeMonitor:anywhere];
  if (here) [NSEvent removeMonitor:here];
  if (front) [NSNotificationCenter.defaultCenter removeObserver:front];
  if (behind) [NSNotificationCenter.defaultCenter removeObserver:behind];
  anywhere = here = front = behind = nil;
  if (combo) UnregisterEventHotKey(combo);
  combo = NULL;
  watching = on != 0;
  held = false;
  if (!on) return 1;
  anywhere = [NSEvent addGlobalMonitorForEventsMatchingMask:NSEventMaskFlagsChanged handler:^(NSEvent *e) { (void)e; look(); }];
  here = [NSEvent addLocalMonitorForEventsMatchingMask:NSEventMaskFlagsChanged handler:^NSEvent *(NSEvent *e) { look(); return e; }];
  front = [NSNotificationCenter.defaultCenter addObserverForName:NSApplicationDidBecomeActiveNotification object:nil queue:nil usingBlock:^(NSNotification *n) { (void)n; look(); }];
  behind = [NSNotificationCenter.defaultCenter addObserverForName:NSApplicationDidResignActiveNotification object:nil queue:nil usingBlock:^(NSNotification *n) { (void)n; look_in(100); }];
  look();
  if (!key) return 1;
  if (!combo_hears) {
    EventTypeSpec pressed = { kEventClassKeyboard, kEventHotKeyPressed };
    InstallApplicationEventHandler(combo_pressed, 1, &pressed, NULL, &combo_hears);
  }
  // Bits of `ui.Mods`: Command, Shift, Option, Control.
  UInt32 with = (mods & 1 ? cmdKey : 0) | (mods & 2 ? shiftKey : 0) | (mods & 4 ? optionKey : 0) | (mods & 8 ? controlKey : 0);
  UInt32 code = key == 's' ? kVK_ANSI_S : key == '2' ? kVK_ANSI_2 : UINT32_MAX;
  EventHotKeyID name = { 'ZLOs', 1 };
  return code != UINT32_MAX && RegisterEventHotKey(code, with, name, GetApplicationEventTarget(), 0, &combo) == noErr ? 1 : 2;
}

// ---- the picture ----

// The first ordinary window that is not ZLO's: the system lists them front to back.
static NSDictionary *front_window(void) {
  NSArray *all = CFBridgingRelease(CGWindowListCopyWindowInfo(kCGWindowListOptionOnScreenOnly | kCGWindowListExcludeDesktopElements, kCGNullWindowID));
  for (NSDictionary *w in all) {
    if ([w[(id)kCGWindowOwnerPID] intValue] == getpid() || [w[(id)kCGWindowLayer] intValue] != 0) continue;
    if (w[(id)kCGWindowAlpha] && [w[(id)kCGWindowAlpha] doubleValue] <= 0) continue;
    CGRect at;
    if (CGRectMakeWithDictionaryRepresentation((__bridge CFDictionaryRef)w[(id)kCGWindowBounds], &at) && at.size.width >= 60 && at.size.height >= 40) return w;
  }
  return nil;
}

// Without the permission macOS hands out one flat colour.
static bool blank(CGImageRef image) {
  uint8_t px[256];
  CGColorSpaceRef gray = CGColorSpaceCreateDeviceGray();
  CGContextRef c = CGBitmapContextCreate(px, 16, 16, 8, 16, gray, (CGBitmapInfo)kCGImageAlphaNone);
  CGColorSpaceRelease(gray);
  if (!c) return false;
  CGContextSetInterpolationQuality(c, kCGInterpolationNone);
  CGContextDrawImage(c, CGRectMake(0, 0, 16, 16), image);
  CGContextRelease(c);
  uint8_t low = 255, high = 0;
  for (int i = 0; i < 256; i++) { low = MIN(low, px[i]); high = MAX(high, px[i]); }
  return high - low < 3;
}

static bool save(CGImageRef image, NSURL *to, UTType *kind) {
  CGImageDestinationRef file = CGImageDestinationCreateWithURL((__bridge CFURLRef)to, (__bridge CFStringRef)kind.identifier, 1, NULL);
  if (!file) return false;
  CGImageDestinationAddImage(file, image, (__bridge CFDictionaryRef) @{ (id)kCGImageDestinationLossyCompressionQuality : @0.82 });
  bool good = CGImageDestinationFinalize(file);
  CFRelease(file);
  return good;
}

// The window as a JPEG at `to`, no wider than a model needs to read it. Answers why not, or nil. Through
// `screencapture`, which reads exactly one window and is charged to ZLO because ZLO starts it.
static NSString *picture(uint32_t window, NSURL *to, CGSize *size) {
  enum { WIDEST = 1600 };
  NSURL *raw = [to URLByAppendingPathExtension:@"png"];
  NSTask *task = [NSTask new];
  task.executableURL = [NSURL fileURLWithPath:@"/usr/sbin/screencapture"];
  task.arguments = @[ @"-x", @"-o", @"-t", @"png", [NSString stringWithFormat:@"-l%u", window], raw.path ];
  task.standardInput = task.standardOutput = task.standardError = NSFileHandle.fileHandleWithNullDevice;
  dispatch_semaphore_t ended = dispatch_semaphore_create(0);
  task.terminationHandler = ^(NSTask *t) { (void)t; dispatch_semaphore_signal(ended); };
  NSError *why = nil;
  if (![task launchAndReturnError:&why]) return [NSString stringWithFormat:@"Could not start the capture (%@).", why.localizedDescription];
  if (dispatch_semaphore_wait(ended, dispatch_time(DISPATCH_TIME_NOW, 6 * NSEC_PER_SEC))) { [task terminate]; return @"The window capture timed out."; }
  CGImageSourceRef file = CGImageSourceCreateWithURL((__bridge CFURLRef)raw, NULL);
  CGImageRef whole = file ? CGImageSourceCreateImageAtIndex(file, 0, NULL) : NULL;
  if (file) CFRelease(file);
  [NSFileManager.defaultManager removeItemAtURL:raw error:nil];
  if (!whole) return @"The window capture failed. The window may have closed or moved to another Space.";
  if (blank(whole)) { CGImageRelease(whole); return @"The capture came back blank. Allow ZLO under System Settings › Privacy & Security › Screen Recording, then try again."; }
  double k = MIN(1.0, (double)WIDEST / CGImageGetWidth(whole));
  size_t w = (size_t)lround(CGImageGetWidth(whole) * k), h = MAX((size_t)1, (size_t)lround(CGImageGetHeight(whole) * k));
  CGColorSpaceRef srgb = CGColorSpaceCreateWithName(kCGColorSpaceSRGB);
  CGContextRef c = CGBitmapContextCreate(NULL, w, h, 8, 0, srgb, (CGBitmapInfo)kCGImageAlphaNoneSkipLast);
  CGColorSpaceRelease(srgb);
  CGImageRef small = NULL;
  if (c) {
    CGContextSetInterpolationQuality(c, kCGInterpolationHigh);
    CGContextDrawImage(c, CGRectMake(0, 0, w, h), whole);
    small = CGBitmapContextCreateImage(c);
    CGContextRelease(c);
  }
  CGImageRelease(whole);
  bool good = small && save(small, to, UTTypeJPEG);
  if (small) CGImageRelease(small);
  *size = CGSizeMake(w, h);
  return good ? nil : @"Could not encode the capture.";
}

// The app's icon as a small PNG, best effort: the chip has one of its own without it.
static NSString *icon(pid_t pid, NSURL *to) {
  NSImage *image = [NSRunningApplication runningApplicationWithProcessIdentifier:pid].icon;
  if (!image) return @"";
  NSRect at = NSMakeRect(0, 0, 64, 64);
  CGImageRef px = [image CGImageForProposedRect:&at context:nil hints:nil];
  return px && save(px, to, UTTypePNG) ? to.path : @"";
}

// ---- what the window says ----

static NSString *tidy(NSString *text) {
  NSMutableArray *words = [NSMutableArray new];
  for (NSString *w in [text componentsSeparatedByCharactersInSet:NSCharacterSet.whitespaceAndNewlineCharacterSet]) if (w.length) [words addObject:w];
  NSString *line = [words componentsJoinedByString:@" "];
  if (line.length <= 160) return line;
  NSRange most = [line rangeOfComposedCharacterSequencesForRange:NSMakeRange(0, 160)];
  return [[line substringWithRange:most] stringByAppendingString:@"…"];
}

static NSString *said(id value) {
  if ([value isKindOfClass:NSString.class]) return tidy(value);
  if (![value isKindOfClass:NSNumber.class]) return @"";
  if (CFGetTypeID((__bridge CFTypeRef)value) == CFBooleanGetTypeID()) return [value boolValue] ? @"true" : @"false";
  double n = [value doubleValue];
  return n == floor(n) && fabs(n) < 1e15 ? [NSString stringWithFormat:@"%lld", (long long)n] : [NSString stringWithFormat:@"%.2f", n];
}

static id ask(AXUIElementRef of, CFStringRef what) {
  CFTypeRef value = NULL;
  return AXUIElementCopyAttributeValue(of, what, &value) == kAXErrorSuccess ? CFBridgingRelease(value) : nil;
}

static bool is_element(id x) { return x && CFGetTypeID((__bridge CFTypeRef)x) == AXUIElementGetTypeID(); }

// The front window's elements, one a line under the one that holds it. A cap on elements, on depth and on time,
// so that a huge or hung app never holds the picture up, and a budget of about four thousand tokens.
static NSString *walk(pid_t pid, NSString **title, NSString **why) {
  enum { MOST = 2500, DEEPEST = 64, BUDGET = 16000 };
  const double TIME = 1.5;
  if (!AXIsProcessTrusted()) { *why = @"Accessibility permission is off for ZLO."; return nil; }
  CFAbsoluteTime began = CFAbsoluteTimeGetCurrent();
  double (^left)(void) = ^{ return TIME - (CFAbsoluteTimeGetCurrent() - began); };
  void (^limit)(id) = ^(id x) { AXUIElementSetMessagingTimeout((__bridge AXUIElementRef)x, (float)MAX(0.01, MIN(0.25, left()))); };
  id app = CFBridgingRelease(AXUIElementCreateApplication(pid));
  limit(app);
  id window = ask((__bridge AXUIElementRef)app, kAXFocusedWindowAttribute) ?: ask((__bridge AXUIElementRef)app, kAXMainWindowAttribute);
  if (!is_element(window)) { NSArray *all = ask((__bridge AXUIElementRef)app, kAXWindowsAttribute); window = [all isKindOfClass:NSArray.class] ? all.firstObject : nil; }
  if (!is_element(window)) { *why = @"The app reports no window to accessibility."; return nil; }
  if (left() < 0) { *why = @"The app did not answer accessibility in time."; return nil; }
  limit(window);
  *title = said(ask((__bridge AXUIElementRef)window, kAXTitleAttribute));
  NSArray *names = @[ @"AXRole", @"AXTitle", @"AXDescription", @"AXValue", @"AXPosition", @"AXSize", @"AXChildren" ];
  NSSet *controls = [NSSet setWithArray:@[ @"AXButton", @"AXCheckBox", @"AXRadioButton", @"AXPopUpButton", @"AXMenuButton", @"AXComboBox", @"AXTextField", @"AXTextArea", @"AXSearchField", @"AXSlider", @"AXLink", @"AXTab", @"AXDisclosureTriangle", @"AXIncrementor" ]];
  NSMutableArray *stack = [NSMutableArray arrayWithObject:@[ window, @0 ]];
  NSMutableArray<NSNumber *> *above = [NSMutableArray new]; // the depths of the lines this one is under
  NSMutableString *out = [NSMutableString new];
  NSUInteger seen = 0, bytes = 0;
  bool cut = false;
  while (stack.count) {
    if (seen >= MOST || left() < 0) { cut = true; break; }
    id x = stack.lastObject[0];
    NSUInteger depth = [stack.lastObject[1] unsignedIntegerValue];
    [stack removeLastObject];
    limit(x);
    CFArrayRef got = NULL;
    if (AXUIElementCopyMultipleAttributeValues((__bridge AXUIElementRef)x, (__bridge CFArrayRef)names, 0, &got) != kAXErrorSuccess) continue;
    NSArray *v = CFBridgingRelease(got);
    if (v.count < names.count) continue;
    seen++;
    NSArray *kids = [v[6] isKindOfClass:NSArray.class] ? v[6] : @[];
    if (depth + 1 >= DEEPEST) { cut |= kids.count > 0; kids = @[]; }
    NSUInteger room = MOST > seen + stack.count ? MOST - seen - stack.count : 0;
    if (kids.count > room) { cut = true; kids = [kids subarrayWithRange:NSMakeRange(0, room)]; }
    for (id kid in kids.reverseObjectEnumerator) [stack addObject:@[ kid, @(depth + 1) ]];

    while (above.count && above.lastObject.unsignedIntegerValue >= depth) [above removeLastObject];
    NSString *role = said(v[0]), *name = said(v[1]), *about = said(v[2]), *value = said(v[3]);
    NSString *label = !name.length || [name isEqual:about] ? about : !about.length ? name : [NSString stringWithFormat:@"%@ (%@)", name, about];
    if (!label.length && !value.length && ![controls containsObject:role]) continue;
    NSMutableString *line = [[@"" stringByPaddingToLength:2 * above.count withString:@" " startingAtIndex:0] mutableCopy];
    [line appendString:[role hasPrefix:@"AX"] && role.length > 2 ? [role substringFromIndex:2] : role];
    if (label.length) [line appendFormat:@" \"%@\"", label];
    if (value.length && ![value isEqual:label]) [line appendFormat:@" = \"%@\"", value];
    CGPoint at;
    CGSize size;
    if (CFGetTypeID((__bridge CFTypeRef)v[4]) == AXValueGetTypeID() && CFGetTypeID((__bridge CFTypeRef)v[5]) == AXValueGetTypeID() &&
        AXValueGetValue((__bridge AXValueRef)v[4], kAXValueTypeCGPoint, &at) && AXValueGetValue((__bridge AXValueRef)v[5], kAXValueTypeCGSize, &size))
      [line appendFormat:@" @%.0f,%.0f %.0fx%.0f", at.x, at.y, size.width, size.height];
    [line appendString:@"\n"];
    NSUInteger n = [line lengthOfBytesUsingEncoding:NSUTF8StringEncoding];
    if (bytes + n > BUDGET) { cut = true; break; }
    [out appendString:line];
    bytes += n;
    [above addObject:@(depth)];
  }
  if (cut) [out appendString:@"… (tree cut short to stay small)\n"];
  return out;
}

// Takes one beside the app's own work, into the folder `dir`. It comes back as the event "snap" with the path of
// what was found, as JSON, or "snap-failed" with why.
uint64_t zlo_mac_snap_take(uint64_t with_text, const uint8_t *dir, size_t dir_len) {
  static uint64_t taken;
  NSURL *into = [NSURL fileURLWithPath:zlo_mac_text(dir, dir_len) isDirectory:YES];
  uint64_t n = ++taken;
  dispatch_async(dispatch_get_global_queue(QOS_CLASS_USER_INITIATED, 0), ^{
    @autoreleasepool {
      NSDictionary *w = front_window();
      if (!w) { zlo_mac_tell(@"snap-failed", @"No window of another app is on screen."); return; }
      [NSFileManager.defaultManager createDirectoryAtURL:into withIntermediateDirectories:YES attributes:@{ NSFilePosixPermissions : @0700 } error:nil];
      pid_t pid = [w[(id)kCGWindowOwnerPID] intValue];
      // The words and the picture side by side, so that they are of one moment.
      __block NSString *words = nil, *title = nil, *without = nil;
      dispatch_group_t both = dispatch_group_create();
      if (with_text) dispatch_group_async(both, dispatch_get_global_queue(QOS_CLASS_USER_INITIATED, 0), ^{ @autoreleasepool { NSString *t = nil, *y = nil; words = walk(pid, &t, &y); title = t; without = y; } });
      NSURL *jpeg = [into URLByAppendingPathComponent:[NSString stringWithFormat:@"%d-%llu.jpg", getpid(), n]];
      CGSize size = CGSizeZero;
      NSString *failed = picture([w[(id)kCGWindowNumber] unsignedIntValue], jpeg, &size);
      dispatch_group_wait(both, DISPATCH_TIME_FOREVER);
      if (failed) { zlo_mac_tell(@"snap-failed", failed); return; }
      CGRect at = CGRectZero;
      CGRectMakeWithDictionaryRepresentation((__bridge CFDictionaryRef)w[(id)kCGWindowBounds], &at);
      NSString *named = w[(id)kCGWindowName];
      NSDictionary *all = @{
        @"app" : w[(id)kCGWindowOwnerName] ?: @"", @"title" : named.length ? named : title ?: @"", @"picture" : jpeg.path,
        @"icon" : icon(pid, [into URLByAppendingPathComponent:[NSString stringWithFormat:@"%d-%llu.png", getpid(), n]]),
        @"x" : @(at.origin.x), @"y" : @(at.origin.y), @"w" : @(at.size.width), @"h" : @(at.size.height),
        @"px_w" : @((int)size.width), @"px_h" : @((int)size.height), @"tree" : words ?: @"", @"without" : without ?: @"",
      };
      NSURL *found = [into URLByAppendingPathComponent:[NSString stringWithFormat:@"%d-%llu.json", getpid(), n]];
      if ([[NSJSONSerialization dataWithJSONObject:all options:0 error:nil] writeToURL:found atomically:YES]) zlo_mac_tell(@"snap", found.path);
      else zlo_mac_tell(@"snap-failed", @"Could not save the capture.");
    }
  });
  return 1;
}
