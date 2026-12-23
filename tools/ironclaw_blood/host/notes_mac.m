// The notifications of `zlo.host.Window` on macOS: showing one, and hearing what is pressed on it
// (the Rune app's `alerts/macos.rs`). The system keeps them by the app's bundle: a program run
// outside one shows none, for its notification center raises there.
#import <Foundation/Foundation.h>
#import <UserNotifications/UserNotifications.h>
#include "window.h"

// The center knows buttons as categories, handed over all at once. One that is not among the
// newest any more loses its buttons and keeps its click.
enum { CATEGORIES = 24, WAITING = 64 };

@interface ZloNotes : NSObject <UNUserNotificationCenterDelegate>
@property(nonatomic, strong) NSMutableArray<UNNotificationCategory *> *offered;
@property(nonatomic, strong) NSMutableArray<NSString *> *pressed;
@end

static ZloNotes *notes;

@implementation ZloNotes

- (void)userNotificationCenter:(UNUserNotificationCenter *)center didReceiveNotificationResponse:(UNNotificationResponse *)response withCompletionHandler:(void (^)(void))done {
  (void)center;
  NSString *action = response.actionIdentifier;
  // Put away without a press: nothing to do.
  if (![action isEqualToString:UNNotificationDismissActionIdentifier]) {
    if ([action isEqualToString:UNNotificationDefaultActionIdentifier]) action = @"default";
    @synchronized(self) {
      if (self.pressed.count < WAITING) [self.pressed addObject:[NSString stringWithFormat:@"%@\n%@", response.notification.request.identifier, action]];
    }
    zlo_window_ring();
  }
  done();
}

// Shown while the app is in front as well.
- (void)userNotificationCenter:(UNUserNotificationCenter *)center willPresentNotification:(UNNotification *)n withCompletionHandler:(void (^)(UNNotificationPresentationOptions))done {
  (void)center; (void)n;
  done(UNNotificationPresentationOptionList | UNNotificationPresentationOptionBanner | UNNotificationPresentationOptionSound);
}

@end

static NSString *text(const uint8_t *bytes, size_t len) { return [[NSString alloc] initWithBytes:bytes length:len encoding:NSUTF8StringEncoding] ?: @""; }

// Asks the person once whether ZLO may; macOS remembers the answer. A check of the real window
// (`dev/window-check`) must not put that question on the screen.
uint64_t zlo_window_notes(void) {
  if (notes) return 1;
  if (!NSBundle.mainBundle.bundleIdentifier || getenv("ZLO_NO_NOTIFICATIONS")) return 0;
  @autoreleasepool {
    notes = [ZloNotes new];
    notes.offered = [NSMutableArray new];
    notes.pressed = [NSMutableArray new];
    UNUserNotificationCenter *center = UNUserNotificationCenter.currentNotificationCenter;
    center.delegate = notes;
    [center requestAuthorizationWithOptions:UNAuthorizationOptionBadge | UNAuthorizationOptionSound | UNAuthorizationOptionAlert
                          completionHandler:^(BOOL granted, NSError *why) { (void)granted; (void)why; }];
  }
  return 1;
}

// `buttons` are their words, a line each; a press on one comes back as its place.
uint64_t zlo_window_note(const uint8_t *tag, size_t tag_len, const uint8_t *title, size_t title_len, const uint8_t *body, size_t body_len, const uint8_t *buttons, size_t buttons_len) {
  if (!notes) return 0;
  @autoreleasepool {
    UNUserNotificationCenter *center = UNUserNotificationCenter.currentNotificationCenter;
    NSString *name = text(tag, tag_len);
    UNMutableNotificationContent *content = [UNMutableNotificationContent new];
    content.title = text(title, title_len);
    content.body = text(body, body_len);
    if (buttons_len) {
      NSMutableArray *actions = [NSMutableArray new];
      for (NSString *label in [text(buttons, buttons_len) componentsSeparatedByString:@"\n"])
        [actions addObject:[UNNotificationAction actionWithIdentifier:[NSString stringWithFormat:@"%lu", (unsigned long)actions.count] title:label options:UNNotificationActionOptionNone]];
      if (notes.offered.count >= CATEGORIES) [notes.offered removeObjectAtIndex:0];
      [notes.offered addObject:[UNNotificationCategory categoryWithIdentifier:name actions:actions intentIdentifiers:@[] options:UNNotificationCategoryOptionNone]];
      [center setNotificationCategories:[NSSet setWithArray:notes.offered]];
      content.categoryIdentifier = name;
    }
    // One with the same tag takes the place of the one before.
    [center addNotificationRequest:[UNNotificationRequest requestWithIdentifier:name content:content trigger:nil] withCompletionHandler:nil];
  }
  return 1;
}

int64_t zlo_window_pressed(uint8_t *out, size_t cap) {
  if (!notes) return 0;
  @synchronized(notes) {
    NSData *first = [notes.pressed.firstObject dataUsingEncoding:NSUTF8StringEncoding];
    if (!first) return 0;
    [notes.pressed removeObjectAtIndex:0];
    size_t n = first.length < cap ? first.length : cap;
    memcpy(out, first.bytes, n);
    return (int64_t)n;
  }
}
