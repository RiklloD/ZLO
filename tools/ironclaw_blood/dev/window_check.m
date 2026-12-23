// For `dev/window-check`: `window_check PID` waits for that program's window and prints its number and frame
// (no permission is needed for that); `window_check --may-look` says whether pictures of it may be taken,
// without asking anyone; `window_check --idle` prints the seconds since the person last did anything;
// `window_check --awake` says whether the screen is on: on a sleeping one every window counts as hidden.
#import <AppKit/AppKit.h>

int main(int argc, char **argv) {
  @autoreleasepool {
    NSString *what = argc > 1 ? @(argv[1]) : @"";
    if ([what isEqual:@"--may-look"]) return CGPreflightScreenCaptureAccess() ? 0 : 1;
    if ([what isEqual:@"--awake"]) return CGDisplayIsAsleep(CGMainDisplayID()) ? 1 : 0;
    if ([what isEqual:@"--idle"]) return printf("%d\n", (int)CGEventSourceSecondsSinceLastEventType(kCGEventSourceStateHIDSystemState, kCGAnyInputEventType)), 0;
    for (int i = 0; i < 80; i++) {
      NSArray *all = CFBridgingRelease(CGWindowListCopyWindowInfo(kCGWindowListOptionOnScreenOnly, kCGNullWindowID));
      for (NSDictionary *w in all) {
        if ([w[(id)kCGWindowOwnerPID] intValue] != what.intValue || [w[(id)kCGWindowLayer] intValue] != 0) continue;
        NSDictionary *b = w[(id)kCGWindowBounds];
        printf("%d %d,%d %dx%d\n", [w[(id)kCGWindowNumber] intValue], [b[@"X"] intValue], [b[@"Y"] intValue], [b[@"Width"] intValue], [b[@"Height"] intValue]);
        return 0;
      }
      usleep(50000);
    }
    puts("no window");
  }
  return 1;
}
