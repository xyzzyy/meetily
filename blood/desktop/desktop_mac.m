/* The macOS desktop, for `desktop.blood`: an item in the menu bar with a menu, notifications, whether
 * apps should be dark, running only once, and files that are dropped on the window. AppKit wants all
 * of it on the main thread, which is the one that has the window and calls everything here. */
#import <AppKit/AppKit.h>
#import <Metal/Metal.h>
#import <UserNotifications/UserNotifications.h>
#include <fcntl.h>
#include <objc/runtime.h>
#include <os/lock.h>
#include <stdint.h>
#include <string.h>
#include <sys/file.h>
#include <sys/sysctl.h>
#include <unistd.h>

#define MOST_EVENTS 16
#define CLICKED (-2)
#define CHANGED (-3)
#define RUNNING 1 /* what `open` returns when the app runs already */
#define OVER 1
#define AWAY 2
#define DROPPED 3

static void on_main(dispatch_block_t work) {
    if (NSThread.isMainThread) work();
    else dispatch_async(dispatch_get_main_queue(), work);
}

@interface MeetilyDesktop : NSObject <UNUserNotificationCenterDelegate>
@property(nonatomic, strong) NSStatusItem *item;
@property(nonatomic, copy) NSString *front; /* the name of what a second start of the app posts */
@property(nonatomic, assign) int lock;
@property(nonatomic, assign) int dark;
@property(nonatomic, assign) int recording;
@property(nonatomic, assign) BOOL asked; /* for permission to notify */
@end

static MeetilyDesktop *the; /* the one that is open, for the dock and for drops */
static os_unfair_lock guard = OS_UNFAIR_LOCK_INIT;
static int32_t events[MOST_EVENTS];
static int waiting;

/* Wakes the window loop, which waits for AppKit events, so that it looks for news at once. */
static void wake(void) {
    dispatch_async(dispatch_get_main_queue(), ^{
        if (!NSApp) return;
        NSEvent *nudge = [NSEvent otherEventWithType:NSEventTypeApplicationDefined location:NSZeroPoint modifierFlags:0 timestamp:0 windowNumber:0 context:nil subtype:0 data1:0 data2:0];
        if (nudge) [NSApp postEvent:nudge atStart:NO];
    });
}

static void tell(int32_t event) {
    os_unfair_lock_lock(&guard);
    if (waiting < MOST_EVENTS) events[waiting++] = event;
    os_unfair_lock_unlock(&guard);
    wake();
}

static int wants_dark(void) {
    CFPreferencesAppSynchronize(kCFPreferencesAnyApplication);
    CFPropertyListRef style = CFPreferencesCopyAppValue(CFSTR("AppleInterfaceStyle"), kCFPreferencesAnyApplication);
    int dark = style && CFGetTypeID(style) == CFStringGetTypeID() && CFStringCompare(style, CFSTR("Dark"), kCFCompareCaseInsensitive) == kCFCompareEqualTo;
    if (style) CFRelease(style);
    return dark;
}

/* Bundled, the app can use the Notification Center. Started from a terminal, it has no bundle. */
static BOOL bundled(void) { return NSBundle.mainBundle.bundleIdentifier.length > 0 && [NSBundle.mainBundle.bundlePath hasSuffix:@".app"]; }

@implementation MeetilyDesktop
- (void)chose:(NSMenuItem *)sender { tell((int32_t)sender.tag); }

- (void)other:(NSNotification *)note {
    (void)note;
    tell(CLICKED);
}

- (void)look:(NSNotification *)note {
    (void)note;
    int dark = wants_dark();
    if (dark == self.dark) return;
    self.dark = dark;
    tell(CHANGED);
}

- (void)userNotificationCenter:(UNUserNotificationCenter *)center willPresentNotification:(UNNotification *)notification withCompletionHandler:(void (^)(UNNotificationPresentationOptions))done {
    (void)center, (void)notification;
    done(UNNotificationPresentationOptionBanner | UNNotificationPresentationOptionList);
}

- (void)userNotificationCenter:(UNUserNotificationCenter *)center didReceiveNotificationResponse:(UNNotificationResponse *)response withCompletionHandler:(void (^)(void))done {
    (void)center, (void)response;
    tell(CLICKED);
    done();
}
@end

/* The icon: a waveform in the colour of the menu bar, and a red dot while recording. */
static void show(MeetilyDesktop *h) {
    NSStatusBarButton *button = h.item.button;
    if (!button) return;
    NSImage *image = [NSImage imageWithSystemSymbolName:h.recording ? @"record.circle.fill" : @"waveform" accessibilityDescription:@"Meetily"];
    if (h.recording && image) {
        NSImageSymbolConfiguration *red = [NSImageSymbolConfiguration configurationWithPaletteColors:@[ NSColor.whiteColor, NSColor.systemRedColor ]];
        image = [image imageWithSymbolConfiguration:red];
        image.template = NO;
    } else image.template = YES;
    button.image = image;
    button.toolTip = h.recording ? @"Meetily \u2013 Recording" : @"Meetily";
}

/* The app's delegate belongs to Blood, which only tells a window that is open when the icon in the
 * dock is clicked. When the window is hidden, this tells the app too. */
static IMP blood_reopen;
static BOOL reopen(id me, SEL name, NSApplication *app, BOOL visible) {
    if (!visible) tell(CLICKED);
    return blood_reopen ? ((BOOL (*)(id, SEL, NSApplication *, BOOL))blood_reopen)(me, name, app, visible) : YES;
}

static void hear_dock(void) {
    static dispatch_once_t once;
    dispatch_once(&once, ^{
        Class delegate = objc_getClass("UiAppDelegate");
        SEL name = @selector(applicationShouldHandleReopen:hasVisibleWindows:);
        Method m = delegate ? class_getInstanceMethod(delegate, name) : NULL;
        if (m) blood_reopen = method_setImplementation(m, (IMP)reopen);
        else if (delegate) class_addMethod(delegate, name, (IMP)reopen, "c@:@c");
    });
}

static uint64_t fnv(const uint8_t *text, size_t size) {
    uint64_t h = 1469598103934665603u;
    for (size_t i = 0; i < size; i++) h = (h ^ text[i]) * 1099511628211u;
    return h;
}

void meetily_desktop_close(uint64_t handle) {
    MeetilyDesktop *h = (__bridge_transfer MeetilyDesktop *)(void *)(uintptr_t)handle;
    [NSDistributedNotificationCenter.defaultCenter removeObserver:h];
    if (h.item) [NSStatusBar.systemStatusBar removeStatusItem:h.item];
    if (bundled() && UNUserNotificationCenter.currentNotificationCenter.delegate == h) UNUserNotificationCenter.currentNotificationCenter.delegate = nil;
    if (h.lock >= 0) close(h.lock);
    if (the == h) the = nil;
}

/* Returns 0 when there is no desktop, and `RUNNING` when the app runs already with the data that
 * `name` stands for. That one comes to the front then. */
uint64_t meetily_desktop_open(const uint8_t *name, size_t size) {
    @autoreleasepool {
        [NSApplication sharedApplication];
        uint64_t key = fnv(name, size);
        NSString *path = [NSTemporaryDirectory() stringByAppendingPathComponent:[NSString stringWithFormat:@"meetily-blood-%016llx.lock", (unsigned long long)key]];
        NSString *front = [NSString stringWithFormat:@"org.meetily.blood.front.%016llx", (unsigned long long)key];
        int lock = open(path.fileSystemRepresentation, O_RDWR | O_CREAT | O_CLOEXEC, 0600);
        if (lock >= 0 && flock(lock, LOCK_EX | LOCK_NB) != 0) {
            char text[32] = {0};
            ssize_t got = pread(lock, text, sizeof text - 1, 0);
            close(lock);
            pid_t other = got > 0 ? (pid_t)atoi(text) : 0;
            if (other > 0) [[NSRunningApplication runningApplicationWithProcessIdentifier:other] activateWithOptions:NSApplicationActivateAllWindows];
            [NSDistributedNotificationCenter.defaultCenter postNotificationName:front object:nil userInfo:nil deliverImmediately:YES];
            return RUNNING;
        }
        if (lock >= 0) {
            char text[32];
            int length = snprintf(text, sizeof text, "%d\n", (int)getpid());
            if (ftruncate(lock, 0) == 0) (void)pwrite(lock, text, (size_t)length, 0);
        }
        MeetilyDesktop *h = [MeetilyDesktop new];
        h.lock = lock;
        h.front = front;
        h.dark = wants_dark();
        h.item = [NSStatusBar.systemStatusBar statusItemWithLength:NSSquareStatusItemLength];
        h.item.menu = [NSMenu new];
        show(h);
        NSDistributedNotificationCenter *everyone = NSDistributedNotificationCenter.defaultCenter;
        [everyone addObserver:h selector:@selector(other:) name:front object:nil suspensionBehavior:NSNotificationSuspensionBehaviorDeliverImmediately];
        [everyone addObserver:h selector:@selector(look:) name:@"AppleInterfaceThemeChangedNotification" object:nil suspensionBehavior:NSNotificationSuspensionBehaviorDeliverImmediately];
        if (bundled()) UNUserNotificationCenter.currentNotificationCenter.delegate = h;
        hear_dock();
        the = h;
        return (uint64_t)(uintptr_t)(__bridge_retained void *)h;
    }
}

/* Returns the next event, or 0 when there is none. */
int32_t meetily_desktop_next(uint64_t handle) {
    (void)handle;
    int32_t event = 0;
    os_unfair_lock_lock(&guard);
    if (waiting > 0) {
        event = events[0];
        memmove(events, events + 1, sizeof events[0] * (size_t)--waiting);
    }
    os_unfair_lock_unlock(&guard);
    return event;
}

static MeetilyDesktop *from(uint64_t handle) { return (__bridge MeetilyDesktop *)(void *)(uintptr_t)handle; }

int32_t meetily_desktop_dark(uint64_t handle) { return from(handle).dark; }

/* The user can hide the item with Command-drag, but AppKit keeps it visible otherwise. */
int32_t meetily_desktop_tray(uint64_t handle) { return from(handle).item.visible ? 1 : 0; }

/* Replaces the menu. Each line has an id, `+` or `-` for whether it can be chosen, and a label. */
void meetily_desktop_menu(uint64_t handle, const uint8_t *text, size_t size, int32_t recording) {
    MeetilyDesktop *h = from(handle);
    NSString *all = [[NSString alloc] initWithBytes:text length:size encoding:NSUTF8StringEncoding] ?: @"";
    on_main(^{
        NSMenu *menu = [NSMenu new];
        menu.autoenablesItems = NO;
        for (NSString *line in [all componentsSeparatedByString:@"\n"]) {
            NSUInteger at = 0;
            NSInteger id = 0;
            while (at < line.length && [line characterAtIndex:at] >= '0' && [line characterAtIndex:at] <= '9') id = id * 10 + ([line characterAtIndex:at++] - '0');
            if (at >= line.length) continue;
            BOOL enabled = [line characterAtIndex:at] == '+';
            NSString *label = [line substringFromIndex:at + 1];
            if (label.length == 0) {
                [menu addItem:NSMenuItem.separatorItem];
                continue;
            }
            NSMenuItem *item = [[NSMenuItem alloc] initWithTitle:label action:@selector(chose:) keyEquivalent:@""];
            item.target = h;
            item.tag = id;
            item.enabled = enabled;
            [menu addItem:item];
        }
        h.item.menu = menu;
        if (h.recording != recording) {
            h.recording = recording;
            show(h);
        }
    });
}

void meetily_desktop_notify(uint64_t handle, const uint8_t *title, size_t title_size, const uint8_t *body, size_t body_size) {
    MeetilyDesktop *h = from(handle);
    NSString *heading = [[NSString alloc] initWithBytes:title length:title_size encoding:NSUTF8StringEncoding] ?: @"Meetily";
    NSString *text = [[NSString alloc] initWithBytes:body length:body_size encoding:NSUTF8StringEncoding] ?: @"";
    if (!bundled()) {
        /* Without a bundle the Notification Center doesn't know the app. Script Editor's can say it. */
        NSTask *task = [NSTask new];
        task.executableURL = [NSURL fileURLWithPath:@"/usr/bin/osascript"];
        task.arguments = @[ @"-e", @"on run argv", @"-e", @"display notification (item 2 of argv) with title (item 1 of argv)", @"-e", @"end run", heading, text ];
        task.standardOutput = NSFileHandle.fileHandleWithNullDevice;
        task.standardError = NSFileHandle.fileHandleWithNullDevice;
        [task launchAndReturnError:nil];
        return;
    }
    UNUserNotificationCenter *center = UNUserNotificationCenter.currentNotificationCenter;
    void (^post)(void) = ^{
        UNMutableNotificationContent *content = [UNMutableNotificationContent new];
        content.title = heading;
        content.body = text;
        UNNotificationRequest *request = [UNNotificationRequest requestWithIdentifier:NSUUID.UUID.UUIDString content:content trigger:nil];
        [center addNotificationRequest:request withCompletionHandler:nil];
    };
    if (h.asked) {
        post();
        return;
    }
    h.asked = YES;
    [center requestAuthorizationWithOptions:UNAuthorizationOptionAlert | UNAuthorizationOptionSound completionHandler:^(BOOL granted, NSError *error) {
        (void)error;
        if (granted) post();
    }];
}

/* How much memory the computer has in KB. */
uint64_t meetily_desktop_memory(void) {
    uint64_t bytes = 0;
    size_t size = sizeof bytes;
    return sysctlbyname("hw.memsize", &bytes, &size, NULL, 0) == 0 ? bytes / 1024 : 0;
}

/* The memory in MB that Metal lets the graphics use. On Apple Silicon it shares the computer's. */
uint64_t meetily_desktop_graphics(void) {
    id<MTLDevice> device = MTLCreateSystemDefaultDevice();
    return device ? device.recommendedMaxWorkingSetSize / (1024 * 1024) : 0;
}

/* Files that are dropped on the window. Blood's windows take none, so its content view gets a class
 * of its own that does. */
static int over, told;
static NSString *files; /* what was dropped, a path on each line */

static NSArray<NSURL *> *dragged(id<NSDraggingInfo> info) {
    return [info.draggingPasteboard readObjectsForClasses:@[ NSURL.class ] options:@{NSPasteboardURLReadingFileURLsOnlyKey : @YES}] ?: @[];
}

static NSDragOperation entered(id me, SEL name, id<NSDraggingInfo> info) {
    (void)me, (void)name;
    over = dragged(info).count > 0;
    wake();
    return over ? NSDragOperationCopy : NSDragOperationNone;
}

static NSDragOperation updated(id me, SEL name, id<NSDraggingInfo> info) {
    (void)me, (void)name, (void)info;
    return over ? NSDragOperationCopy : NSDragOperationNone;
}

static void exited(id me, SEL name, id<NSDraggingInfo> info) {
    (void)me, (void)name, (void)info;
    over = 0;
    wake();
}

static BOOL prepare(id me, SEL name, id<NSDraggingInfo> info) {
    (void)me, (void)name;
    return dragged(info).count > 0;
}

static BOOL perform(id me, SEL name, id<NSDraggingInfo> info) {
    (void)me, (void)name;
    NSMutableString *text = [NSMutableString new];
    for (NSURL *url in dragged(info))
        if (url.fileURL && url.path) [text appendFormat:@"%@\n", url.path];
    over = 0;
    if (text.length == 0) return NO;
    files = text;
    wake();
    return YES;
}

static Class droppable(Class base) {
    NSString *name = [NSString stringWithFormat:@"MeetilyDrop_%s", class_getName(base)];
    Class made = objc_getClass(name.UTF8String);
    if (made) return made;
    made = objc_allocateClassPair(base, name.UTF8String, 0);
    if (!made) return Nil;
    class_addMethod(made, @selector(draggingEntered:), (IMP)entered, "Q@:@");
    class_addMethod(made, @selector(draggingUpdated:), (IMP)updated, "Q@:@");
    class_addMethod(made, @selector(draggingExited:), (IMP)exited, "v@:@");
    class_addMethod(made, @selector(prepareForDragOperation:), (IMP)prepare, "c@:@");
    class_addMethod(made, @selector(performDragOperation:), (IMP)perform, "c@:@");
    objc_registerClassPair(made);
    return made;
}

/* The app has a new window: the newest one that is AppKit's own kind, not a panel. Lets files be
 * dropped on it. The icon comes from the bundle. */
void meetily_desktop_opened(void) {
    on_main(^{
        NSWindow *window = nil;
        for (NSWindow *w in NSApp.windows)
            if (w.visible && ![w isKindOfClass:NSPanel.class] && w.contentView) window = w;
        NSView *root = window.contentView;
        if (!root) return;
        if (![NSStringFromClass(object_getClass(root)) hasPrefix:@"MeetilyDrop_"]) {
            Class made = droppable(object_getClass(root));
            if (!made) return;
            object_setClass(root, made);
        }
        [root registerForDraggedTypes:@[ NSPasteboardTypeFileURL ]];
        over = told = 0;
    });
}

/* What has happened since the last time, or 0. */
int32_t meetily_desktop_drag(void) {
    if (files) {
        told = 0;
        return DROPPED;
    }
    if (over == told) return 0;
    told = over;
    return over ? OVER : AWAY;
}

/* Hands over what was dropped, a path on each line. Returns how long it is, and keeps it when that is
 * more than `room`. */
uint64_t meetily_desktop_dropped(uint8_t *out, uint64_t room) {
    if (!files) return 0;
    const char *text = files.UTF8String;
    uint64_t size = text ? strlen(text) : 0;
    if (size <= room) {
        if (size) memcpy(out, text, size);
        files = nil;
    }
    return size;
}
