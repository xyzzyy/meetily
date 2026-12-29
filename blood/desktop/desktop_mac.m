/* The macOS desktop, for `desktop.blood`: an item in the menu bar with a menu, notifications, whether
 * apps should be dark, running only once, and files that are dropped on the window. AppKit wants all
 * of it on the main thread, which is the one that has the window and calls everything here. */
#import <AppKit/AppKit.h>
#import <Metal/Metal.h>
#import <UserNotifications/UserNotifications.h>
#include <errno.h>
#include <fcntl.h>
#include <limits.h>
#include <objc/runtime.h>
#include <os/lock.h>
#include <stdint.h>
#include <stdlib.h>
#include <string.h>
#include <sys/file.h>
#include <sys/stat.h>
#include <sys/sysctl.h>
#include <unistd.h>

#define MOST_EVENTS 16
#define CLICKED (-2)
#define CHANGED (-3)
#define QUIT (-4)
#define RUNNING 1 /* what `open` returns when the app runs already */
#define UNGUARDED 2 /* and when nothing can say whether it does */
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
@property(nonatomic, copy) NSString *lockPath;
@property(nonatomic, assign) int lock;
@property(nonatomic, copy) NSString *inoFront;
@property(nonatomic, copy) NSString *inoLockPath;
@property(nonatomic, assign) int inoLock;
@property(nonatomic, strong) NSMutableArray<NSValue *> *quits; /* suspended kAEQuitApplication AppleEvents */
@property(nonatomic, assign) int dark;
@property(nonatomic, assign) int recording;
@property(nonatomic, assign) BOOL asked; /* for permission to notify */
- (void)installQuitHandler;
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
    else if (event == QUIT) events[MOST_EVENTS - 1] = event;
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
- (instancetype)init {
    self = [super init];
    if (self) {
        _lock = -1;
        _inoLock = -1;
        _quits = [NSMutableArray new];
    }
    return self;
}

- (void)installQuitHandler {
    [NSAppleEventManager.sharedAppleEventManager setEventHandler:self
                                                     andSelector:@selector(handleQuit:withReplyEvent:)
                                                   forEventClass:kCoreEventClass
                                                      andEventID:kAEQuitApplication];
}

- (void)launched:(NSNotification *)note {
    (void)note;
    [self installQuitHandler];
}

/* External quit (AppleScript, Dock menu, logout/restart): suspend the AppleEvent so Blood's
 * nextEventMatchingMask loop stays responsive (NSTerminateLater would block in AppKit's modal
 * loop), then reply YES after shutdown completes or userCanceledErr (-128) if the user stays. */
- (void)handleQuit:(NSAppleEventDescriptor *)event withReplyEvent:(NSAppleEventDescriptor *)reply {
    (void)event, (void)reply;
    NSAppleEventManagerSuspensionID suspended = [NSAppleEventManager.sharedAppleEventManager suspendCurrentAppleEvent];
    if (suspended) [self.quits addObject:[NSValue valueWithPointer:suspended]];
    tell(QUIT);
}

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
 * dock is clicked, and closes that window when the app should quit. The app wants to know the first
 * when the window is hidden too. And closing the window doesn't end the app, while quitting has to,
 * after the app has asked about a recording that runs. */
static IMP blood_reopen;
static BOOL reopen(id me, SEL name, NSApplication *app, BOOL visible) {
    if (!visible) tell(CLICKED);
    return blood_reopen ? ((BOOL (*)(id, SEL, NSApplication *, BOOL))blood_reopen)(me, name, app, visible) : YES;
}

/* Quit in the dock's menu, the end of the session, and other apps. */
static IMP blood_terminate;
static NSApplicationTerminateReply terminate(id me, SEL name, NSApplication *app) {
    if (the) {
        tell(QUIT);
        return NSTerminateCancel;
    }
    return blood_terminate ? ((NSApplicationTerminateReply(*)(id, SEL, NSApplication *))blood_terminate)(me, name, app) : NSTerminateNow;
}

/* Quit in the app's menu, which is also Command-Q. */
static IMP blood_quit;
static void quit(id me, SEL name, id sender) {
    if (the) {
        /* Holding the keys down isn't an answer to the question. */
        NSEvent *now = NSApp.currentEvent;
        if (now.type == NSEventTypeKeyDown && now.isARepeat) return;
        tell(QUIT);
    } else if (blood_quit) ((void (*)(id, SEL, id))blood_quit)(me, name, sender);
}

/* Puts `mine` in the place of a method. Returns the one that was there, if any. */
static IMP instead(Class class, SEL name, IMP mine, const char *types) {
    Method m = class_getInstanceMethod(class, name);
    if (m) return method_setImplementation(m, mine);
    class_addMethod(class, name, mine, types);
    return NULL;
}

static void hear_app(void) {
    static dispatch_once_t once;
    dispatch_once(&once, ^{
        Class delegate = objc_getClass("UiAppDelegate");
        if (!delegate) return;
        blood_reopen = instead(delegate, @selector(applicationShouldHandleReopen:hasVisibleWindows:), (IMP)reopen, "c@:@c");
        blood_terminate = instead(delegate, @selector(applicationShouldTerminate:), (IMP)terminate, "Q@:@");
        blood_quit = instead(delegate, sel_registerName("cmdQuit:"), (IMP)quit, "v@:@");
    });
}

/* The one path of a file that may have several, through links or from another folder. It need not be
 * there yet, but its folder does. */
static NSString *settled(NSString *path) {
    char real[PATH_MAX];
    if (realpath(path.fileSystemRepresentation, real)) return @(real);
    NSString *folder = path.stringByDeletingLastPathComponent;
    if (!realpath(folder.length ? folder.fileSystemRepresentation : ".", real)) return path;
    return [@(real) stringByAppendingPathComponent:path.lastPathComponent];
}

/* Says that the app can't start. From a terminal, the message there is enough. */
static void complain(int why) {
    fprintf(stderr, "Meetily can't tell whether it runs already: %s\n", strerror(why));
    if (!bundled()) return;
    NSAlert *alert = [NSAlert new];
    alert.alertStyle = NSAlertStyleCritical;
    alert.messageText = @"Meetily can\u2019t start";
    alert.informativeText = [NSString stringWithFormat:@"It can\u2019t tell whether it runs already, because its temporary folder can\u2019t be used: %s. Check that the disk isn\u2019t full.", strerror(why)];
    [NSApp activateIgnoringOtherApps:YES];
    [alert runModal];
}

static uint64_t fnv(const uint8_t *text, size_t size) {
    uint64_t h = 1469598103934665603u;
    for (size_t i = 0; i < size; i++) h = (h ^ text[i]) * 1099511628211u;
    return h;
}

static uint64_t inode_key(const struct stat *st) {
    uint64_t pair[2] = {(uint64_t)st->st_dev, (uint64_t)st->st_ino};
    return fnv((const uint8_t *)pair, sizeof pair);
}

/* Acquires a non-blocking exclusive flock on `path`, verifying that `path` still names the locked
 * inode so a concurrent close that unlinks while holding flock can never leave a lock on an
 * unlinked orphan. Returns >= 0 on success, -1 if already locked, or -2 on OS error. */
static int acquire_lock(const char *path, pid_t *other_pid, int *err_out) {
    *other_pid = 0;
    *err_out = 0;
    for (int tries = 0; tries < 64; tries++) {
        int fd = open(path, O_RDWR | O_CREAT | O_CLOEXEC, 0600);
        if (fd < 0) {
            *err_out = errno;
            return -2;
        }
        int held;
        do held = flock(fd, LOCK_EX | LOCK_NB);
        while (held != 0 && errno == EINTR);
        if (held != 0) {
            if (errno == EWOULDBLOCK) {
                char text[32] = {0};
                ssize_t got = pread(fd, text, sizeof text - 1, 0);
                close(fd);
                *other_pid = got > 0 ? (pid_t)atoi(text) : 0;
                return -1;
            }
            *err_out = errno;
            close(fd);
            return -2;
        }
        struct stat st_fd, st_path;
        if (fstat(fd, &st_fd) != 0) {
            *err_out = errno;
            close(fd);
            return -2;
        }
        if (stat(path, &st_path) == 0 && st_fd.st_dev == st_path.st_dev && st_fd.st_ino == st_path.st_ino) {
            char text[32];
            int length = snprintf(text, sizeof text, "%d\n", (int)getpid());
            if (ftruncate(fd, 0) == 0) (void)pwrite(fd, text, (size_t)length, 0);
            return fd;
        }
        close(fd);
    }
    *err_out = EAGAIN;
    return -2;
}

/* Unlinks the lock file while still holding flock, then closes the descriptor. */
static void release_lock(int *fd, NSString *path) {
    if (*fd < 0) return;
    if (path.length > 0) (void)unlink(path.fileSystemRepresentation);
    close(*fd);
    *fd = -1;
}

static void activate_other(pid_t other, NSString *front) {
    if (other > 0) [[NSRunningApplication runningApplicationWithProcessIdentifier:other] activateWithOptions:NSApplicationActivateAllWindows];
    if (front.length > 0) [NSDistributedNotificationCenter.defaultCenter postNotificationName:front object:nil userInfo:nil deliverImmediately:YES];
}

static void reply_quits(MeetilyDesktop *h, BOOL allow) {
    if (!h || h.quits.count == 0) return;
    NSArray<NSValue *> *pending = [h.quits copy];
    [h.quits removeAllObjects];
    NSAppleEventManager *manager = NSAppleEventManager.sharedAppleEventManager;
    for (NSValue *value in pending) {
        NSAppleEventManagerSuspensionID suspended = (NSAppleEventManagerSuspensionID)value.pointerValue;
        if (!suspended) continue;
        if (!allow) {
            NSAppleEventDescriptor *reply = [manager replyAppleEventForSuspensionID:suspended];
            [reply setDescriptor:[NSAppleEventDescriptor descriptorWithInt32:userCanceledErr] forKeyword:keyErrorNumber];
        }
        [manager resumeWithSuspensionID:suspended];
    }
}

static void dismiss_folder(void);

void meetily_desktop_close(uint64_t handle) {
    @autoreleasepool {
        dismiss_folder();
        MeetilyDesktop *h = (__bridge_transfer MeetilyDesktop *)(void *)(uintptr_t)handle;
        [NSDistributedNotificationCenter.defaultCenter removeObserver:h];
        [NSNotificationCenter.defaultCenter removeObserver:h];
        [NSAppleEventManager.sharedAppleEventManager removeEventHandlerForEventClass:kCoreEventClass andEventID:kAEQuitApplication];
        if (h.item) [NSStatusBar.systemStatusBar removeStatusItem:h.item];
        if (bundled() && UNUserNotificationCenter.currentNotificationCenter.delegate == h) UNUserNotificationCenter.currentNotificationCenter.delegate = nil;
        int ilock = h.inoLock;
        h.inoLock = -1;
        release_lock(&ilock, h.inoLockPath);
        int plock = h.lock;
        h.lock = -1;
        release_lock(&plock, h.lockPath);
        if (the == h) the = nil;
        /* Reply to any suspended quit AppleEvents after cleanup and lock release. */
        reply_quits(h, YES);
    }
}

/* Returns `RUNNING` when the app runs already with the database at the path `name`. That one comes to
 * the front then. Returns `UNGUARDED`, and says so, when that can't be found out: two of them would take
 * each other's running recording for one that was cut off. */
uint64_t meetily_desktop_open(const uint8_t *name, size_t size) {
    @autoreleasepool {
        [NSApplication sharedApplication];
        NSString *given = [[NSString alloc] initWithBytes:name length:size encoding:NSUTF8StringEncoding];
        NSString *resolved = given ? settled(given) : nil;
        const char *file = resolved ? resolved.fileSystemRepresentation : NULL;
        uint64_t pkey = file ? fnv((const uint8_t *)file, strlen(file)) : fnv(name, size);
        NSString *ppath = [NSTemporaryDirectory() stringByAppendingPathComponent:[NSString stringWithFormat:@"meetily-blood-p-%016llx.lock", (unsigned long long)pkey]];
        NSString *pfront = [NSString stringWithFormat:@"org.meetily.blood.front.p.%016llx", (unsigned long long)pkey];

        int ilock = -1;
        NSString *ipath = nil;
        NSString *ifront = nil;
        struct stat dbst;
        pid_t other = 0;
        int err = 0;
        if (file && stat(file, &dbst) == 0 && S_ISREG(dbst.st_mode)) {
            uint64_t ikey = inode_key(&dbst);
            ipath = [NSTemporaryDirectory() stringByAppendingPathComponent:[NSString stringWithFormat:@"meetily-blood-i-%016llx.lock", (unsigned long long)ikey]];
            ifront = [NSString stringWithFormat:@"org.meetily.blood.front.i.%016llx", (unsigned long long)ikey];
            ilock = acquire_lock(ipath.fileSystemRepresentation, &other, &err);
            if (ilock == -1) {
                activate_other(other, ifront);
                return RUNNING;
            }
            if (ilock == -2) {
                complain(err);
                return UNGUARDED;
            }
        }

        int plock = acquire_lock(ppath.fileSystemRepresentation, &other, &err);
        if (plock == -1) {
            release_lock(&ilock, ipath);
            activate_other(other, pfront);
            return RUNNING;
        }
        if (plock == -2) {
            release_lock(&ilock, ipath);
            complain(err);
            return UNGUARDED;
        }

        MeetilyDesktop *h = [MeetilyDesktop new];
        h.lock = plock;
        h.lockPath = ppath;
        h.front = pfront;
        h.inoLock = ilock;
        h.inoLockPath = ipath;
        h.inoFront = ifront;
        h.dark = wants_dark();
        h.item = [NSStatusBar.systemStatusBar statusItemWithLength:NSSquareStatusItemLength];
        h.item.menu = [NSMenu new];
        show(h);
        NSDistributedNotificationCenter *everyone = NSDistributedNotificationCenter.defaultCenter;
        [everyone addObserver:h selector:@selector(other:) name:pfront object:nil suspensionBehavior:NSNotificationSuspensionBehaviorDeliverImmediately];
        if (ifront) [everyone addObserver:h selector:@selector(other:) name:ifront object:nil suspensionBehavior:NSNotificationSuspensionBehaviorDeliverImmediately];
        [everyone addObserver:h selector:@selector(look:) name:@"AppleInterfaceThemeChangedNotification" object:nil suspensionBehavior:NSNotificationSuspensionBehaviorDeliverImmediately];
        [NSNotificationCenter.defaultCenter addObserver:h selector:@selector(launched:) name:NSApplicationDidFinishLaunchingNotification object:NSApp];
        [h installQuitHandler];
        if (bundled()) UNUserNotificationCenter.currentNotificationCenter.delegate = h;
        hear_app();
        the = h;
        /* The app asks for the theme and the item only when it hears of news. */
        tell(CHANGED);
        return (uint64_t)(uintptr_t)(__bridge_retained void *)h;
    }
}

/* Acquires the inode lock once a newly created database exists on disk, so hard links to it map to
 * the same single-instance lock. Returns `RUNNING` if another copy already owns the inode. */
uint64_t meetily_desktop_bind(uint64_t handle, const uint8_t *name, size_t size) {
    @autoreleasepool {
        MeetilyDesktop *h = (__bridge MeetilyDesktop *)(void *)(uintptr_t)handle;
        if (!h || h.inoLock >= 0) return 0;
        NSString *given = [[NSString alloc] initWithBytes:name length:size encoding:NSUTF8StringEncoding];
        NSString *resolved = given ? settled(given) : nil;
        const char *file = resolved ? resolved.fileSystemRepresentation : NULL;
        struct stat dbst;
        if (!file || stat(file, &dbst) != 0 || !S_ISREG(dbst.st_mode)) return 0;
        uint64_t ikey = inode_key(&dbst);
        NSString *ipath = [NSTemporaryDirectory() stringByAppendingPathComponent:[NSString stringWithFormat:@"meetily-blood-i-%016llx.lock", (unsigned long long)ikey]];
        NSString *ifront = [NSString stringWithFormat:@"org.meetily.blood.front.i.%016llx", (unsigned long long)ikey];
        pid_t other = 0;
        int err = 0;
        int ilock = acquire_lock(ipath.fileSystemRepresentation, &other, &err);
        if (ilock == -1) {
            activate_other(other, ifront);
            return RUNNING;
        }
        if (ilock < 0) return 0;
        h.inoLock = ilock;
        h.inoLockPath = ipath;
        h.inoFront = ifront;
        [NSDistributedNotificationCenter.defaultCenter addObserver:h selector:@selector(other:) name:ifront object:nil suspensionBehavior:NSNotificationSuspensionBehaviorDeliverImmediately];
        return 0;
    }
}

/* Replies userCanceledErr (-128) to any suspended quit AppleEvents when the user chooses to stay. */
void meetily_desktop_stay(uint64_t handle) {
    MeetilyDesktop *h = (__bridge MeetilyDesktop *)(void *)(uintptr_t)handle;
    if (!h) return;
    on_main(^{
        reply_quits(h, NO);
    });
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

/* The app has a new window: the newest one that has a title bar and isn't a panel. It may not be on the
 * screen yet. Lets files be dropped on it. The icon comes from the bundle. */
void meetily_desktop_opened(void) {
    on_main(^{
        if (the) [the installQuitHandler];
        NSWindow *window = nil;
        for (NSWindow *w in NSApp.windows)
            if ((w.styleMask & NSWindowStyleMaskTitled) && ![w isKindOfClass:NSPanel.class] && w.contentView) window = w;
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

/* Opens a page of the privacy settings. Returns 1 if it did. */
int32_t meetily_desktop_privacy(const uint8_t *pane, size_t size) {
    @autoreleasepool {
        NSString *name = [[NSString alloc] initWithBytes:pane length:size encoding:NSUTF8StringEncoding];
        NSURL *url = name ? [NSURL URLWithString:[@"x-apple.systempreferences:com.apple.preference.security?" stringByAppendingString:name]] : nil;
        return url && [NSWorkspace.sharedWorkspace openURL:url] ? 1 : 0;
    }
}

/* Dismisses any open folder panel so a worker waiting on it can exit during shutdown. */
static os_unfair_lock folder_guard = OS_UNFAIR_LOCK_INIT;
static BOOL folder_closing;
static dispatch_semaphore_t folder_answered;
static NSOpenPanel *folder_shown;

static void dismiss_folder(void) {
    os_unfair_lock_lock(&folder_guard);
    folder_closing = YES;
    dispatch_semaphore_t worker = folder_answered;
    os_unfair_lock_unlock(&folder_guard);
    if (worker) dispatch_semaphore_signal(worker);
    if (NSThread.isMainThread) [folder_shown cancel:nil];
}

void meetily_desktop_dismiss_folder(void) { dismiss_folder(); }

/* Lets the user pick a folder, or make one. Writes its path into `out` and returns how long it is, 0
 * when they change their mind, or -1 when it doesn't work. AppKit opens the dialog on the main thread
 * without blocking its loop, so the window still works and quitting dismisses it cleanly. */
int64_t meetily_desktop_folder(const uint8_t *title, size_t title_size, uint8_t *out, size_t room) {
    @autoreleasepool {
        if (NSThread.isMainThread) return -1;
        NSString *caption = [[NSString alloc] initWithBytes:title length:title_size encoding:NSUTF8StringEncoding] ?: @"";
        __block NSString *picked = nil;
        __block BOOL ok = NO;
        dispatch_semaphore_t done = dispatch_semaphore_create(0);
        os_unfair_lock_lock(&folder_guard);
        BOOL late = folder_closing;
        if (!late) folder_answered = done;
        os_unfair_lock_unlock(&folder_guard);
        if (late) return 0;
        dispatch_async(dispatch_get_main_queue(), ^{
            os_unfair_lock_lock(&folder_guard);
            BOOL stop = folder_closing;
            os_unfair_lock_unlock(&folder_guard);
            if (stop) return;
            NSOpenPanel *panel = [NSOpenPanel openPanel];
            panel.title = caption;
            panel.message = caption;
            panel.canChooseFiles = NO;
            panel.canChooseDirectories = YES;
            panel.canCreateDirectories = YES;
            panel.allowsMultipleSelection = NO;
            panel.resolvesAliases = YES;
            panel.level = NSModalPanelWindowLevel;
            folder_shown = panel;
            [NSApp activateIgnoringOtherApps:YES];
            [panel beginWithCompletionHandler:^(NSModalResponse response) {
                ok = response == NSModalResponseOK;
                if (ok) picked = panel.URL.path;
                if (folder_shown == panel) folder_shown = nil;
                dispatch_semaphore_signal(done);
            }];
        });
        dispatch_semaphore_wait(done, DISPATCH_TIME_FOREVER);
        os_unfair_lock_lock(&folder_guard);
        folder_answered = nil;
        late = folder_closing;
        os_unfair_lock_unlock(&folder_guard);
        if (late || !ok) return 0;
        const char *path = picked.fileSystemRepresentation;
        size_t size = path ? strlen(path) : 0;
        if (size == 0 || size > room) return -1;
        memcpy(out, path, size);
        return (int64_t)size;
    }
}
