// Objective-C ARC bridge for Loupe's macOS menu bar app (`Loupe.app` / `loupe-menubar`).
//
// Links only Apple's Cocoa/AppKit and UserNotifications frameworks (minimum macOS 11.0).
// Every Rust callback runs on the main thread; background polling wakes the main thread
// through `dispatch_async(dispatch_get_main_queue(), ...)`.

#import <Cocoa/Cocoa.h>
#import <UserNotifications/UserNotifications.h>
#include <dispatch/dispatch.h>
#include <signal.h>
#include <stdbool.h>
#include <stdint.h>
#include <stdio.h>

// Action tags shared with `crates/menubar/src/macos.rs`.
enum {
    LOUPE_ACTION_OPEN_DASHBOARD = 1,
    LOUPE_ACTION_TOGGLE_NOTIFICATIONS = 2,
    LOUPE_ACTION_QUIT = 3,
};

// Callbacks implemented in `crates/menubar/src/macos.rs`, always called on the main thread.
extern void loupe_rust_on_ready(void);
extern void loupe_rust_on_wake(void);
extern void loupe_rust_on_menu_open(void *menu_handle);
extern void loupe_rust_on_action(int32_t tag);
extern void loupe_rust_on_open_link(const char *link_utf8);
extern void loupe_rust_on_terminate(void);

static NSColor *loupe_alert_color(void) {
    return [NSColor colorWithName:@"LoupeAlertColor"
                  dynamicProvider:^NSColor *(NSAppearance *appearance) {
                      NSAppearanceName match =
                          [appearance bestMatchFromAppearancesWithNames:@[
                              NSAppearanceNameDarkAqua,
                              NSAppearanceNameAqua,
                          ]];
                      if ([match isEqualToString:NSAppearanceNameDarkAqua]) {
                          return [NSColor colorWithSRGBRed:1.0
                                                     green:0.35
                                                      blue:0.40
                                                     alpha:1.0];
                      }
                      return [NSColor colorWithSRGBRed:0.80
                                                 green:0.16
                                                  blue:0.21
                                                 alpha:1.0];
                  }];
}

static BOOL loupe_has_app_bundle(void) {
    NSBundle *bundle = [NSBundle mainBundle];
    NSString *bundleId = bundle.bundleIdentifier;
    NSString *bundlePath = bundle.bundlePath;
    return (bundleId != nil && bundleId.length > 0 && bundlePath != nil &&
            [bundlePath hasSuffix:@".app"]);
}

@interface LoupeAppDelegate
    : NSObject <NSApplicationDelegate, NSMenuDelegate, UNUserNotificationCenterDelegate>
@property(nonatomic, strong) NSStatusItem *statusItem;
@property(nonatomic, strong) NSMenu *menu;
@property(nonatomic, assign) BOOL initialNotificationsEnabled;
@property(nonatomic, assign) BOOL notificationsAvailable;
@property(nonatomic, assign) BOOL authRequested;
@property(nonatomic, strong) dispatch_source_t sigintSource;
@property(nonatomic, strong) dispatch_source_t sigtermSource;
@end

static LoupeAppDelegate *g_delegate = nil;

@implementation LoupeAppDelegate

- (void)setupSignalSources {
    signal(SIGINT, SIG_IGN);
    signal(SIGTERM, SIG_IGN);

    self.sigintSource = dispatch_source_create(DISPATCH_SOURCE_TYPE_SIGNAL, SIGINT, 0,
                                               dispatch_get_main_queue());
    dispatch_source_set_event_handler(self.sigintSource, ^{
        [NSApp terminate:nil];
    });
    dispatch_resume(self.sigintSource);

    self.sigtermSource = dispatch_source_create(DISPATCH_SOURCE_TYPE_SIGNAL, SIGTERM, 0,
                                                dispatch_get_main_queue());
    dispatch_source_set_event_handler(self.sigtermSource, ^{
        [NSApp terminate:nil];
    });
    dispatch_resume(self.sigtermSource);
}

- (void)setupNotifications {
    if (!loupe_has_app_bundle()) {
        self.notificationsAvailable = NO;
        fprintf(stderr,
                "loupe-menubar: running outside Loupe.app; macOS notifications are disabled\n");
        return;
    }
    @try {
        UNUserNotificationCenter *center = [UNUserNotificationCenter currentNotificationCenter];
        center.delegate = self;
        self.notificationsAvailable = YES;
        if (self.initialNotificationsEnabled) {
            [self requestNotificationAuthorizationIfNeeded];
        }
    } @catch (NSException *ex) {
        self.notificationsAvailable = NO;
        fprintf(stderr, "loupe-menubar: UNUserNotificationCenter unavailable: %s\n",
                ex.reason.UTF8String ?: "unknown");
    }
}

- (void)requestNotificationAuthorizationIfNeeded {
    if (!self.notificationsAvailable || self.authRequested) {
        return;
    }
    self.authRequested = YES;
    @try {
        UNUserNotificationCenter *center = [UNUserNotificationCenter currentNotificationCenter];
        UNAuthorizationOptions opts = UNAuthorizationOptionAlert | UNAuthorizationOptionSound;
        [center requestAuthorizationWithOptions:opts
                              completionHandler:^(__unused BOOL granted,
                                                  __unused NSError *error) {
                                  // Respect the user's macOS notification & Focus settings.
                              }];
    } @catch (NSException *ex) {
        self.notificationsAvailable = NO;
        fprintf(stderr, "loupe-menubar: notification authorization failed: %s\n",
                ex.reason.UTF8String ?: "unknown");
    }
}

- (void)applicationDidFinishLaunching:(__unused NSNotification *)notification {
    [NSApp setActivationPolicy:NSApplicationActivationPolicyAccessory];
    [self setupSignalSources];
    [self setupNotifications];

    self.statusItem = [[NSStatusBar systemStatusBar]
        statusItemWithLength:NSVariableStatusItemLength];
    self.menu = [[NSMenu alloc] initWithTitle:@"Loupe"];
    self.menu.delegate = self;
    self.menu.autoenablesItems = NO;
    self.statusItem.menu = self.menu;

    loupe_rust_on_ready();
}

- (void)applicationWillTerminate:(__unused NSNotification *)notification {
    if (self.statusItem != nil) {
        [[NSStatusBar systemStatusBar] removeStatusItem:self.statusItem];
        self.statusItem = nil;
    }
    loupe_rust_on_terminate();
}

- (void)menuNeedsUpdate:(NSMenu *)menu {
    [menu removeAllItems];
    loupe_rust_on_menu_open((__bridge void *)menu);
}

- (void)handleActionItem:(NSMenuItem *)sender {
    int32_t tag = (int32_t)sender.tag;
    if (tag == LOUPE_ACTION_QUIT) {
        [NSApp terminate:nil];
        return;
    }
    loupe_rust_on_action(tag);
}

- (void)handleLinkItem:(NSMenuItem *)sender {
    id obj = sender.representedObject;
    if ([obj isKindOfClass:[NSString class]]) {
        const char *utf8 = [(NSString *)obj UTF8String];
        if (utf8 != NULL) {
            loupe_rust_on_open_link(utf8);
        }
    }
}

// Show banners even when Loupe's menu was just open; Focus / Do Not Disturb still applies.
- (void)userNotificationCenter:(__unused UNUserNotificationCenter *)center
       willPresentNotification:(__unused UNNotification *)notification
         withCompletionHandler:
             (void (^)(UNNotificationPresentationOptions options))completionHandler {
    completionHandler(UNNotificationPresentationOptionBanner |
                      UNNotificationPresentationOptionSound |
                      UNNotificationPresentationOptionList);
}

- (void)userNotificationCenter:(__unused UNUserNotificationCenter *)center
didReceiveNotificationResponse:(UNNotificationResponse *)response
         withCompletionHandler:(void (^)(void))completionHandler {
    if ([response.actionIdentifier isEqualToString:UNNotificationDefaultActionIdentifier]) {
        NSDictionary *info = response.notification.request.content.userInfo;
        id link = info[@"link"];
        if ([link isKindOfClass:[NSString class]]) {
            const char *utf8 = [(NSString *)link UTF8String];
            if (utf8 != NULL) {
                loupe_rust_on_open_link(utf8);
            }
        }
    }
    completionHandler();
}

@end

static NSImage *loupe_image_from_rgba(const uint8_t *rgba, int32_t width, int32_t height,
                                      double point_size, bool is_template) {
    if (rgba == NULL || width <= 0 || height <= 0) {
        return nil;
    }
    NSBitmapImageRep *rep =
        [[NSBitmapImageRep alloc] initWithBitmapDataPlanes:NULL
                                                pixelsWide:width
                                                pixelsHigh:height
                                             bitsPerSample:8
                                           samplesPerPixel:4
                                                  hasAlpha:YES
                                                  isPlanar:NO
                                            colorSpaceName:NSCalibratedRGBColorSpace
                                              bitmapFormat:0
                                               bytesPerRow:width * 4
                                              bitsPerPixel:32];
    if (rep == nil || rep.bitmapData == NULL) {
        return nil;
    }
    memcpy(rep.bitmapData, rgba, (size_t)width * (size_t)height * 4);

    NSImage *image = [[NSImage alloc] initWithSize:NSMakeSize(point_size, point_size)];
    [image addRepresentation:rep];
    [image setTemplate:(is_template ? YES : NO)];
    return image;
}

void loupe_macos_run(bool initial_notifications_enabled) {
    @autoreleasepool {
        NSApplication *app = [NSApplication sharedApplication];
        g_delegate = [[LoupeAppDelegate alloc] init];
        g_delegate.initialNotificationsEnabled = initial_notifications_enabled ? YES : NO;
        app.delegate = g_delegate;
        [app run];
        app.delegate = nil;
        g_delegate = nil;
    }
}

void loupe_macos_wake(void) {
    dispatch_async(dispatch_get_main_queue(), ^{
        loupe_rust_on_wake();
    });
}

void loupe_macos_request_notification_auth(void) {
    if (g_delegate != nil) {
        [g_delegate requestNotificationAuthorizationIfNeeded];
    }
}

void loupe_macos_set_status_item(const uint8_t *rgba, int32_t width, int32_t height,
                                 double point_size, bool is_template, const char *title_utf8,
                                 bool alert_color, const char *tooltip_utf8) {
    if (g_delegate == nil || g_delegate.statusItem == nil) {
        return;
    }
    NSStatusBarButton *button = g_delegate.statusItem.button;
    if (button == nil) {
        return;
    }
    NSImage *image = loupe_image_from_rgba(rgba, width, height, point_size, is_template);
    button.image = image;
    button.imagePosition = NSImageLeft;

    NSString *title = title_utf8 != NULL ? [NSString stringWithUTF8String:title_utf8] : @"";
    if (title == nil || title.length == 0) {
        button.title = @"";
    } else {
        NSFont *font = [NSFont monospacedDigitSystemFontOfSize:13.0
                                                        weight:(alert_color ? NSFontWeightSemibold
                                                                            : NSFontWeightMedium)];
        NSMutableDictionary *attrs = [NSMutableDictionary dictionary];
        attrs[NSFontAttributeName] = font;
        if (alert_color) {
            attrs[NSForegroundColorAttributeName] = loupe_alert_color();
        }
        button.attributedTitle = [[NSAttributedString alloc] initWithString:title
                                                                 attributes:attrs];
    }

    if (tooltip_utf8 != NULL) {
        button.toolTip = [NSString stringWithUTF8String:tooltip_utf8];
    } else {
        button.toolTip = nil;
    }
}

void loupe_macos_menu_add_separator(void *menu_handle) {
    NSMenu *menu = (__bridge NSMenu *)menu_handle;
    [menu addItem:[NSMenuItem separatorItem]];
}

void loupe_macos_menu_add_disabled(void *menu_handle, const char *text_utf8) {
    NSMenu *menu = (__bridge NSMenu *)menu_handle;
    NSString *text = text_utf8 != NULL ? [NSString stringWithUTF8String:text_utf8] : @"";
    NSMenuItem *item = [[NSMenuItem alloc] initWithTitle:(text ?: @"") action:nil keyEquivalent:@""];
    item.enabled = NO;
    [menu addItem:item];
}

void loupe_macos_menu_add_header(void *menu_handle, const char *text_utf8, bool is_alert) {
    NSMenu *menu = (__bridge NSMenu *)menu_handle;
    NSString *text = text_utf8 != NULL ? [NSString stringWithUTF8String:text_utf8] : @"";
    NSMenuItem *item = [[NSMenuItem alloc] initWithTitle:(text ?: @"") action:nil keyEquivalent:@""];
    item.enabled = NO;
    NSFont *font = [NSFont systemFontOfSize:11.0 weight:NSFontWeightSemibold];
    NSColor *color = is_alert ? loupe_alert_color() : [NSColor secondaryLabelColor];
    item.attributedTitle =
        [[NSAttributedString alloc] initWithString:(text ?: @"")
                                        attributes:@{
                                            NSFontAttributeName : font,
                                            NSForegroundColorAttributeName : color,
                                        }];
    [menu addItem:item];
}

void loupe_macos_menu_add_agent(void *menu_handle, const char *title_utf8, const char *meta_utf8,
                                bool is_waiting, const char *link_utf8) {
    NSMenu *menu = (__bridge NSMenu *)menu_handle;
    NSString *title = title_utf8 != NULL ? [NSString stringWithUTF8String:title_utf8] : @"Untitled";
    NSString *meta = meta_utf8 != NULL ? [NSString stringWithUTF8String:meta_utf8] : @"";

    NSMutableAttributedString *attr = [[NSMutableAttributedString alloc] init];
    NSFont *titleFont = [NSFont menuFontOfSize:13.0];
    NSFont *metaFont = [NSFont menuFontOfSize:12.0];

    if (is_waiting) {
        NSAttributedString *mark = [[NSAttributedString alloc]
            initWithString:@"◆ "
                attributes:@{
                    NSFontAttributeName : titleFont,
                    NSForegroundColorAttributeName : loupe_alert_color(),
                }];
        [attr appendAttributedString:mark];
    }
    NSAttributedString *titlePart = [[NSAttributedString alloc]
        initWithString:(title ?: @"Untitled")
            attributes:@{
                NSFontAttributeName : titleFont,
            }];
    [attr appendAttributedString:titlePart];

    if (meta != nil && meta.length > 0) {
        NSAttributedString *metaPart = [[NSAttributedString alloc]
            initWithString:[NSString stringWithFormat:@"  —  %@", meta]
                attributes:@{
                    NSFontAttributeName : metaFont,
                    NSForegroundColorAttributeName : [NSColor secondaryLabelColor],
                }];
        [attr appendAttributedString:metaPart];
    }

    NSMenuItem *item = [[NSMenuItem alloc] initWithTitle:attr.string
                                                  action:nil
                                           keyEquivalent:@""];
    item.attributedTitle = attr;

    if (link_utf8 != NULL) {
        NSString *link = [NSString stringWithUTF8String:link_utf8];
        if (link != nil && link.length > 0) {
            item.target = g_delegate;
            item.action = @selector(handleLinkItem:);
            item.representedObject = link;
            item.enabled = YES;
        } else {
            item.enabled = NO;
        }
    } else {
        item.enabled = NO;
    }
    [menu addItem:item];
}

void loupe_macos_menu_add_action(void *menu_handle, const char *title_utf8, int32_t tag,
                                 int32_t checked_state) {
    NSMenu *menu = (__bridge NSMenu *)menu_handle;
    NSString *title = title_utf8 != NULL ? [NSString stringWithUTF8String:title_utf8] : @"";
    NSMenuItem *item = [[NSMenuItem alloc] initWithTitle:(title ?: @"")
                                                  action:@selector(handleActionItem:)
                                           keyEquivalent:@""];
    item.target = g_delegate;
    item.tag = tag;
    item.enabled = YES;
    if (checked_state > 0) {
        item.state = NSControlStateValueOn;
    } else if (checked_state == 0) {
        item.state = NSControlStateValueOff;
    }
    [menu addItem:item];
}

void loupe_macos_notify(const char *id_utf8, const char *title_utf8, const char *body_utf8,
                        const char *link_utf8) {
    if (g_delegate == nil || !g_delegate.notificationsAvailable) {
        return;
    }
    [g_delegate requestNotificationAuthorizationIfNeeded];
    @try {
        NSString *identifier = id_utf8 != NULL ? [NSString stringWithUTF8String:id_utf8] : nil;
        NSString *title = title_utf8 != NULL ? [NSString stringWithUTF8String:title_utf8] : @"";
        NSString *body = body_utf8 != NULL ? [NSString stringWithUTF8String:body_utf8] : @"";
        if (identifier == nil || identifier.length == 0) {
            return;
        }
        UNMutableNotificationContent *content = [[UNMutableNotificationContent alloc] init];
        content.title = title ?: @"";
        content.body = body ?: @"";
        content.sound = [UNNotificationSound defaultSound];
        if (link_utf8 != NULL) {
            NSString *link = [NSString stringWithUTF8String:link_utf8];
            if (link != nil && link.length > 0) {
                content.userInfo = @{@"link" : link};
            }
        }
        UNNotificationRequest *request = [UNNotificationRequest requestWithIdentifier:identifier
                                                                              content:content
                                                                              trigger:nil];
        UNUserNotificationCenter *center = [UNUserNotificationCenter currentNotificationCenter];
        [center addNotificationRequest:request
                 withCompletionHandler:^(__unused NSError *error) {
                     // Delivery failures are non-fatal; macOS Focus or disabled permissions
                     // can suppress banners by user preference.
                 }];
    } @catch (NSException *ex) {
        fprintf(stderr, "loupe-menubar: failed to schedule notification: %s\n",
                ex.reason.UTF8String ?: "unknown");
    }
}
