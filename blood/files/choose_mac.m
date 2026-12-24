/* The dialog of macOS for picking a file, for `sound.blood`. AppKit opens it on the main thread, which
 * has the window. The worker that asks waits for the answer. */
#import <AppKit/AppKit.h>
#import <UniformTypeIdentifiers/UniformTypeIdentifiers.h>
#include <stdint.h>
#include <string.h>

#define NONE 0 /* the user changed their mind */
#define BROKEN (-1)

/* Writes the path into `out` as UTF-8 and returns how long it is. `kinds` is like `*.mp3 *.wav`. */
int64_t meetily_files_choose(const uint8_t *title, uint64_t title_len, const uint8_t *kinds, uint64_t kinds_len, uint8_t *out, uint64_t out_len) {
    NSString *caption = [[NSString alloc] initWithBytes:title length:title_len encoding:NSUTF8StringEncoding] ?: @"";
    NSString *patterns = [[NSString alloc] initWithBytes:kinds length:kinds_len encoding:NSUTF8StringEncoding] ?: @"";
    __block int64_t length = BROKEN;
    dispatch_block_t ask = ^{
        @autoreleasepool {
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
            [NSApp activateIgnoringOtherApps:YES];
            if ([panel runModal] != NSModalResponseOK) {
                length = NONE;
                return;
            }
            const char *path = panel.URL.fileSystemRepresentation;
            size_t size = path ? strlen(path) : 0;
            if (size == 0 || size > out_len) return;
            memcpy(out, path, size);
            length = (int64_t)size;
        }
    };
    if (NSThread.isMainThread) ask();
    else dispatch_sync(dispatch_get_main_queue(), ask);
    return length;
}
