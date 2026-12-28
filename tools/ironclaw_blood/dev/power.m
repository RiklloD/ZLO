// For `dev/power`. As a program: `power PID SECONDS` prints what the graphics chip of the whole computer takes meanwhile, in
// mW, and the milliseconds a second the process PID works (0 for none). The first is read as `powermetrics` reads it, and
// needs no root. Time on the chip says little: it slows its clock when there is little to do.
// As a library put into a build of ours: its window takes no focus, shows a corner of 40 points at the edge of the screen,
// is taken for the one in front and for seen, so that it draws as it does before a person, also while the screen is locked.
#import <AppKit/AppKit.h>
#import <QuartzCore/QuartzCore.h>
#ifdef POWER_TOOL
#include <libproc.h>
#include <mach/mach_time.h>
typedef struct IOReportSubscription *Reports;
extern CFMutableDictionaryRef IOReportCopyChannelsInGroup(CFStringRef, CFStringRef, uint64_t, uint64_t, uint64_t);
extern Reports IOReportCreateSubscription(void *, CFMutableDictionaryRef, CFMutableDictionaryRef *, uint64_t, CFTypeRef);
extern CFDictionaryRef IOReportCreateSamples(Reports, CFMutableDictionaryRef, CFTypeRef);
extern CFDictionaryRef IOReportCreateSamplesDelta(CFDictionaryRef, CFDictionaryRef, CFTypeRef);
extern int64_t IOReportSimpleGetIntegerValue(CFDictionaryRef, int);
extern CFStringRef IOReportChannelGetChannelName(CFDictionaryRef);

static double worked(int pid) {
  struct rusage_info_v4 r = { 0 };
  mach_timebase_info_data_t t;
  mach_timebase_info(&t);
  if (pid) proc_pid_rusage(pid, RUSAGE_INFO_V4, (rusage_info_t *)&r);
  return (double)(r.ri_user_time + r.ri_system_time) * t.numer / t.denom / 1e6;
}
int main(int argc, char **argv) {
  if (argc != 3) return 2;
  int pid = atoi(argv[1]);
  double s = atof(argv[2]), before = worked(pid), nj = 0;
  CFMutableDictionaryRef all = IOReportCopyChannelsInGroup(CFSTR("Energy Model"), NULL, 0, 0, 0), ours = NULL;
  Reports r = all ? IOReportCreateSubscription(NULL, all, &ours, 0, NULL) : NULL;
  if (!r) return fputs("this Mac does not say what its graphics chip takes\n", stderr), 1;
  CFDictionaryRef a = IOReportCreateSamples(r, ours, NULL);
  usleep((useconds_t)(s * 1e6));
  CFDictionaryRef d = IOReportCreateSamplesDelta(a, IOReportCreateSamples(r, ours, NULL), NULL);
  for (id c in (__bridge NSArray *)CFDictionaryGetValue(d, CFSTR("IOReportChannels")))
    if ([(__bridge NSString *)IOReportChannelGetChannelName((__bridge CFDictionaryRef)c) isEqual:@"GPU Energy"]) nj += IOReportSimpleGetIntegerValue((__bridge CFDictionaryRef)c, 0);
  printf("%.0f %.0f\n", nj / 1e6 / s, (worked(pid) - before) / s);
  return 0;
}
#else
#import <objc/runtime.h>
@implementation NSApplication (Calm)
- (void)calm_activate:(BOOL)x { (void)x; }
- (BOOL)calm_policy:(NSInteger)p { (void)p; return [self calm_policy:NSApplicationActivationPolicyAccessory]; }
@end
@implementation NSWindow (Calm)
- (NSWindowOcclusionState)calm_occlusion { return NSWindowOcclusionStateVisible; }
- (CADisplayLink *)calm_link:(id)to selector:(SEL)s { return [NSScreen.mainScreen displayLinkWithTarget:to selector:s]; }
- (NSRect)calm_constrain:(NSRect)r toScreen:(NSScreen *)s { (void)s; return r; }
- (void)calm_front:(id)x { (void)x; [self orderFrontRegardless]; }
- (void)calm_regardless {
  static BOOL once;
  NSRect s = NSScreen.mainScreen.frame;
  if (self.styleMask & NSWindowStyleMaskTitled) [self setFrameOrigin:NSMakePoint(NSMaxX(s) - 40, NSMinY(s) + 40 - self.frame.size.height)];
  [self calm_regardless];
  if (once) return;
  once = YES;
  dispatch_after(dispatch_time(DISPATCH_TIME_NOW, NSEC_PER_SEC / 2), dispatch_get_main_queue(), ^{
    [self.delegate windowDidBecomeKey:[NSNotification notificationWithName:NSWindowDidBecomeKeyNotification object:self]];
  });
}
@end
static void swap(Class c, SEL a, SEL b) { method_exchangeImplementations(class_getInstanceMethod(c, a), class_getInstanceMethod(c, b)); }
__attribute__((constructor)) static void begin(void) {
  swap(NSApplication.class, @selector(activateIgnoringOtherApps:), @selector(calm_activate:));
  swap(NSApplication.class, @selector(setActivationPolicy:), @selector(calm_policy:));
  swap(NSWindow.class, @selector(makeKeyAndOrderFront:), @selector(calm_front:));
  swap(NSWindow.class, @selector(orderFrontRegardless), @selector(calm_regardless));
  swap(NSWindow.class, @selector(constrainFrameRect:toScreen:), @selector(calm_constrain:toScreen:));
  swap(NSWindow.class, @selector(occlusionState), @selector(calm_occlusion));
  swap(NSWindow.class, @selector(displayLinkWithTarget:selector:), @selector(calm_link:selector:));
}
#endif
