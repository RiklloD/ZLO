// What a hand does on macOS that Blood's window does not hear of: files dropped on it, and a pinch.
#import <AppKit/AppKit.h>
#include "mac.h"

void *blood_mac_nswindow(uint64_t host);

// Files lie above the whole window for a drag alone: the pointer goes through it.
@interface ZloDrop : NSView <NSDraggingDestination>
@property(nonatomic) BOOL takes;
@end

static NSArray<NSURL *> *files_of(id<NSDraggingInfo> drag) {
  return [drag.draggingPasteboard readObjectsForClasses:@[ NSURL.class ] options:@{ NSPasteboardURLReadingFileURLsOnlyKey : @YES }];
}

@implementation ZloDrop
- (NSView *)hitTest:(NSPoint)point { (void)point; return nil; }

- (NSDragOperation)draggingEntered:(id<NSDraggingInfo>)drag {
  if (!self.takes || !(drag.draggingSourceOperationMask & NSDragOperationCopy) || !files_of(drag).count) return NSDragOperationNone;
  zlo_mac_tell(@"drop-over", @"1");
  return NSDragOperationCopy;
}

- (void)draggingExited:(id<NSDraggingInfo>)drag { (void)drag; zlo_mac_tell(@"drop-over", @"0"); }

- (BOOL)performDragOperation:(id<NSDraggingInfo>)drag {
  zlo_mac_tell(@"drop-over", @"0");
  // Addresses, a line each; an event has room for 16 KB of them.
  NSMutableString *list = [NSMutableString new];
  NSUInteger told = 0;
  for (NSURL *file in files_of(drag)) {
    NSString *at = file.filePathURL.absoluteString;
    if (!at) continue;
    if (list.length + at.length > 12000) { zlo_mac_tell(@"drop", list); list = [NSMutableString new]; }
    [list appendFormat:@"%@\n", at];
    told++;
  }
  if (list.length) zlo_mac_tell(@"drop", list);
  return told > 0;
}
@end

static ZloDrop *drop;
static id pinches;

uint64_t zlo_mac_hands(uint64_t host, uint64_t files) {
  NSWindow *win = (__bridge NSWindow *)blood_mac_nswindow(host);
  if (!win.contentView) return 0;
  if (!drop) {
    drop = [[ZloDrop alloc] initWithFrame:win.contentView.bounds];
    drop.autoresizingMask = NSViewWidthSizable | NSViewHeightSizable;
    [drop registerForDraggedTypes:@[ NSPasteboardTypeFileURL ]];
    pinches = [NSEvent addLocalMonitorForEventsMatchingMask:NSEventMaskMagnify handler:^NSEvent *(NSEvent *e) {
      if (!e.window || e.window == drop.window) zlo_mac_tell(@"pinch", e.phase & (NSEventPhaseEnded | NSEventPhaseCancelled) ? @"end" : [NSString stringWithFormat:@"%.5f", e.magnification]);
      return e;
    }];
  }
  if (drop.superview != win.contentView) [win.contentView addSubview:drop positioned:NSWindowAbove relativeTo:nil];
  drop.takes = files != 0;
  return 1;
}
