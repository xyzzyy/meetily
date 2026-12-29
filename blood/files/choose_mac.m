/* The dialog of macOS for picking a file, for `sound.blood`. AppKit opens it on the main thread, which
 * has the window. The worker that asks waits for the answer. The main thread goes on meanwhile, so that
 * the window still works and the app can end. */
#import <AppKit/AppKit.h>
#import <UniformTypeIdentifiers/UniformTypeIdentifiers.h>
#include <os/lock.h>
#include <stdint.h>
#include <string.h>

#define NONE 0 /* the user changed their mind */
#define BROKEN (-1)

static os_unfair_lock guard = OS_UNFAIR_LOCK_INIT; /* for the two below */
static BOOL closing;                               /* the app ends */
static dispatch_semaphore_t answered;              /* what the worker waits for */
static NSOpenPanel *shown;                         /* only for the main thread */

static BOOL ends(void) {
    os_unfair_lock_lock(&guard);
    BOOL yes = closing;
    os_unfair_lock_unlock(&guard);
    return yes;
}

/* What the user picked. The worker reads it once the main thread is done with it. */
@interface MeetilyAnswer : NSObject
@property(nonatomic, copy) NSString *path;
@property(nonatomic, assign) BOOL picked;
@end
@implementation MeetilyAnswer
@end

static void ask(NSString *caption, NSString *patterns, MeetilyAnswer *answer, dispatch_semaphore_t done) {
    NSMutableArray<UTType *> *types = [NSMutableArray new];
    for (NSString *pattern in [patterns componentsSeparatedByString:@" "]) {
        NSString *ending = [pattern hasPrefix:@"*."] ? [pattern substringFromIndex:2] : pattern;
        UTType *type = ending.length ? [UTType typeWithFilenameExtension:ending] : nil;
        if (type) [types addObject:type];
    }
    NSOpenPanel *panel = [NSOpenPanel openPanel];
    panel.title = caption;
    panel.message = caption;
    panel.canChooseFiles = YES;
    panel.canChooseDirectories = NO;
    panel.allowsMultipleSelection = NO;
    panel.resolvesAliases = YES;
    if (types.count) panel.allowedContentTypes = types;
    /* In front of the window, which could hide it otherwise. */
    panel.level = NSModalPanelWindowLevel;
    shown = panel;
    [NSApp activateIgnoringOtherApps:YES];
    [panel beginWithCompletionHandler:^(NSModalResponse response) {
        answer.picked = response == NSModalResponseOK;
        if (answer.picked) answer.path = panel.URL.path;
        if (shown == panel) shown = nil;
        dispatch_semaphore_signal(done);
    }];
}

/* Writes the path into `out` as UTF-8 and returns how long it is. `kinds` is like `*.mp3 *.wav`. Not
 * for the main thread. */
int64_t meetily_files_choose(const uint8_t *title, uint64_t title_len, const uint8_t *kinds, uint64_t kinds_len, uint8_t *out, uint64_t out_len) {
    @autoreleasepool {
        if (NSThread.isMainThread) return BROKEN;
        NSString *caption = [[NSString alloc] initWithBytes:title length:title_len encoding:NSUTF8StringEncoding] ?: @"";
        NSString *patterns = [[NSString alloc] initWithBytes:kinds length:kinds_len encoding:NSUTF8StringEncoding] ?: @"";
        MeetilyAnswer *answer = [MeetilyAnswer new];
        dispatch_semaphore_t done = dispatch_semaphore_create(0);
        os_unfair_lock_lock(&guard);
        BOOL late = closing;
        if (!late) answered = done;
        os_unfair_lock_unlock(&guard);
        if (late) return NONE;
        dispatch_async(dispatch_get_main_queue(), ^{
            if (!ends()) ask(caption, patterns, answer, done);
        });
        dispatch_semaphore_wait(done, DISPATCH_TIME_FOREVER);
        os_unfair_lock_lock(&guard);
        answered = nil;
        late = closing;
        os_unfair_lock_unlock(&guard);
        if (late || !answer.picked) return NONE;
        const char *path = answer.path.fileSystemRepresentation;
        size_t size = path ? strlen(path) : 0;
        if (size == 0 || size > out_len) return BROKEN;
        memcpy(out, path, size);
        return (int64_t)size;
    }
}

/* The app ends, and its main thread is about to wait for the worker: the worker gets its answer now, and
 * no other dialog opens. */
void meetily_files_dismiss(void) {
    os_unfair_lock_lock(&guard);
    closing = YES;
    dispatch_semaphore_t worker = answered;
    os_unfair_lock_unlock(&guard);
    if (worker) dispatch_semaphore_signal(worker);
    if (NSThread.isMainThread) [shown cancel:nil];
}
