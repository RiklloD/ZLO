// For `dev/window-page`: `window_drive PID STEP...` drives that program's window and no other, through the
// accessibility interface a screen reader uses and with keys sent to that process alone. The mouse stays where it
// is and nothing is brought to the front. Needs the Accessibility permission for the terminal it runs in.
//   press:LABEL   presses the control called LABEL       see:LABEL   waits until there is one
//   gone:LABEL    waits until there is none              type:TEXT   keys: a text
//   key:NAME      return, escape                         cmd:C       Command and the key C
//   list          every name there is                    wait:MS
#import <AppKit/AppKit.h>
#import <ApplicationServices/ApplicationServices.h>

static pid_t pid;

static id ask(id of, NSString *what) {
  CFTypeRef v = NULL;
  return AXUIElementCopyAttributeValue((__bridge AXUIElementRef)of, (__bridge CFStringRef)what, &v) == kAXErrorSuccess ? CFBridgingRelease(v) : nil;
}

static NSString *text(id v) { return [v isKindOfClass:NSString.class] ? v : @""; }

// Everything in the window, in order.
static NSArray *all(void) {
  id app = CFBridgingRelease(AXUIElementCreateApplication(pid));
  AXUIElementSetMessagingTimeout((__bridge AXUIElementRef)app, 2);
  NSMutableArray *out = [NSMutableArray new], *stack = [(ask(app, @"AXWindows") ?: @[]) mutableCopy];
  // While the screen is locked the app is all there is, and names itself as its window.
  if (stack.count && [text(ask(stack[0], @"AXRole")) isEqual:@"AXApplication"]) { fprintf(stderr, "the screen is locked: no window to drive\n"); exit(3); }
  while (stack.count && out.count < 5000) {
    id x = stack.lastObject;
    [stack removeLastObject];
    [out addObject:x];
    for (id kid in [(NSArray *)(ask(x, @"AXChildren") ?: @[]) reverseObjectEnumerator]) [stack addObject:kid];
  }
  return out;
}

static NSArray<NSString *> *names(id x) { return @[ text(ask(x, @"AXDescription")), text(ask(x, @"AXTitle")), text(ask(x, @"AXValue")) ]; }

static id find(NSString *name) {
  for (id x in all()) if ([names(x) containsObject:name]) return x;
  return nil;
}

static id wait_for(NSString *name, bool there) {
  for (int i = 0; i < 60; i++) {
    id x = find(name);
    if ((x != nil) == there) return x ?: @YES;
    usleep(100000);
  }
  return nil;
}

static void key(CGKeyCode code, CGEventFlags with, NSString *says) {
  for (int down = 1; down >= 0; down--) {
    CGEventRef e = CGEventCreateKeyboardEvent(NULL, code, down);
    CGEventSetFlags(e, with);
    if (says) { UniChar c[8]; NSUInteger n = MIN(says.length, 8u); [says getCharacters:c range:NSMakeRange(0, n)]; CGEventKeyboardSetUnicodeString(e, n, c); }
    CGEventPostToPid(pid, e);
    CFRelease(e);
    usleep(15000);
  }
}

int main(int argc, char **argv) {
  @autoreleasepool {
    if (argc < 2 || !AXIsProcessTrusted()) return fprintf(stderr, "no Accessibility permission here\n"), 2;
    pid = atoi(argv[1]);
    for (int i = 2; i < argc; i++) {
      NSString *step = @(argv[i]);
      NSRange at = [step rangeOfString:@":"];
      NSString *op = at.length ? [step substringToIndex:at.location] : step, *rest = at.length ? [step substringFromIndex:NSMaxRange(at)] : @"";
      bool good = true;
      if ([op isEqual:@"press"]) {
        id x = wait_for(rest, true);
        good = x && AXUIElementPerformAction((__bridge AXUIElementRef)x, kAXPressAction) == kAXErrorSuccess;
      } else if ([op isEqual:@"see"]) good = wait_for(rest, true) != nil;
      else if ([op isEqual:@"gone"]) good = wait_for(rest, false) != nil;
      else if ([op isEqual:@"type"]) for (NSUInteger n = 0; n < rest.length; n++) key(0, 0, [rest substringWithRange:NSMakeRange(n, 1)]);
      else if ([op isEqual:@"key"]) key([rest isEqual:@"return"] ? 36 : 53, 0, nil);
      else if ([op isEqual:@"cmd"]) { const char *row = "1234567890"; const CGKeyCode codes[] = {18, 19, 20, 21, 23, 22, 26, 28, 25, 29}; const char *c = strchr(row, rest.UTF8String[0]); key(c ? codes[c - row] : 40, kCGEventFlagMaskCommand, c ? nil : rest); }
      else if ([op isEqual:@"wait"]) usleep((useconds_t)rest.intValue * 1000);
      else if ([op isEqual:@"list"]) for (id x in all()) { NSArray *n = names(x); printf("%s \"%s\" \"%s\" \"%s\"\n", text(ask(x, @"AXRole")).UTF8String, [n[0] UTF8String], [n[1] UTF8String], [[n[2] substringToIndex:MIN([n[2] length], 80u)] UTF8String]); }
      else good = false;
      if (![op isEqual:@"list"]) printf("%s %s\n", good ? "ok   " : "WRONG", argv[i]);
      if (!good) return 1;
    }
  }
  return 0;
}
