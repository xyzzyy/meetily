/* The Windows desktop, for `desktop.blood`: an icon in the notification area with a menu,
 * notifications, and whether apps should be dark. The icon has a window and a thread of its own, so
 * that an open menu doesn't stop the app. */
#define COBJMACROS
#define WIN32_LEAN_AND_MEAN
#define WINVER 0x0A00
#define _WIN32_WINNT 0x0A00
#include <windows.h>
#include <objbase.h>
#include <shellapi.h>
#include <shobjidl.h>
#include <dxgi.h>
#include <stdint.h>
#include <stdlib.h>
#include <string.h>

#define MOST_ITEMS 16
#define MOST_EVENTS 16
#define CLICKED (-2)
#define CHANGED (-3)
#define RUNNING 1 /* what `open` returns when the app runs already */
#define ON_ICON (WM_APP + 1)
#define ON_LOOK (WM_APP + 2)
#define ON_NOTE (WM_APP + 3)
#define ON_OTHER (WM_APP + 4) /* the app was started a second time */

struct item {
    int32_t id;
    int enabled;
    wchar_t label[128]; /* a line when empty */
};

struct note { wchar_t title[64], body[256]; };

struct host {
    HANDLE thread, ready;
    HWND window;
    wchar_t name[128]; /* tells copies of the app with different data apart */
    UINT again;        /* what Explorer sends after a restart */
    CRITICAL_SECTION lock; /* for everything below */
    struct item items[MOST_ITEMS];
    int count, recording, dark, tray;
    int32_t events[MOST_EVENTS];
    int waiting;
};

static struct host *from(uint64_t handle) { return (struct host *)(uintptr_t)handle; }

static void tell(struct host *h, int32_t event) {
    EnterCriticalSection(&h->lock);
    if (h->waiting < MOST_EVENTS) h->events[h->waiting++] = event;
    LeaveCriticalSection(&h->lock);
}

static int wants_dark(void) {
    DWORD light = 1, size = sizeof light;
    if (RegGetValueW(HKEY_CURRENT_USER, L"Software\\Microsoft\\Windows\\CurrentVersion\\Themes\\Personalize", L"AppsUseLightTheme", RRF_RT_REG_DWORD, NULL, &light, &size)) return -1;
    return light == 0;
}

/* The icon: a red disc, with a white dot in it while recording. */
static HICON draw(int recording) {
    int size = GetSystemMetrics(SM_CXSMICON);
    BITMAPV5HEADER about = {.bV5Size = sizeof about, .bV5Width = size, .bV5Height = -size, .bV5Planes = 1, .bV5BitCount = 32, .bV5Compression = BI_RGB};
    uint32_t *pixels = NULL;
    HBITMAP color = CreateDIBSection(NULL, (BITMAPINFO *)&about, DIB_RGB_COLORS, (void **)&pixels, NULL, 0);
    HBITMAP mask = CreateBitmap(size, size, 1, 1, NULL);
    HICON icon = NULL;
    if (color && mask) {
        /* Sixteen points in each pixel make the edges smooth. */
        for (int y = 0; y < size; y++) {
            for (int x = 0; x < size; x++) {
                int in = 0, dot = 0;
                for (int k = 0; k < 16; k++) {
                    int dx = 8 * x + 2 * (k % 4) + 1 - 4 * size, dy = 8 * y + 2 * (k / 4) + 1 - 4 * size, away = dx * dx + dy * dy;
                    in += away <= 15 * size * size;
                    dot += recording && away <= 3 * size * size;
                }
                uint32_t a = (uint32_t)in * 255 / 16, white = in ? (uint32_t)dot * 255 / (uint32_t)in : 0;
                uint32_t r = 220 + (255 - 220) * white / 255, g = 38 + (255 - 38) * white / 255;
                pixels[y * size + x] = a << 24 | r << 16 | g << 8 | g;
            }
        }
        ICONINFO info = {TRUE, 0, 0, mask, color};
        icon = CreateIconIndirect(&info);
    }
    if (color) DeleteObject(color);
    if (mask) DeleteObject(mask);
    return icon;
}

static void show(struct host *h, DWORD what) {
    EnterCriticalSection(&h->lock);
    int recording = h->recording;
    LeaveCriticalSection(&h->lock);
    NOTIFYICONDATAW n = {.cbSize = sizeof n, .hWnd = h->window, .uID = 1, .uFlags = NIF_ICON | NIF_TIP | NIF_SHOWTIP | NIF_MESSAGE, .uCallbackMessage = ON_ICON};
    n.hIcon = draw(recording);
    lstrcpynW(n.szTip, recording ? L"Meetily \u2013 Recording" : L"Meetily", ARRAYSIZE(n.szTip));
    int there = Shell_NotifyIconW(what, &n);
    if (n.hIcon) DestroyIcon(n.hIcon);
    if (what != NIM_ADD) return;
    n.uVersion = NOTIFYICON_VERSION_4;
    if (there) Shell_NotifyIconW(NIM_SETVERSION, &n);
    EnterCriticalSection(&h->lock);
    int changed = h->tray != there;
    h->tray = there;
    LeaveCriticalSection(&h->lock);
    if (changed) tell(h, CHANGED);
}

static void open_menu(struct host *h, int x, int y) {
    HMENU menu = CreatePopupMenu();
    if (!menu) return;
    EnterCriticalSection(&h->lock);
    for (int i = 0; i < h->count; i++) {
        const struct item *one = &h->items[i];
        /* An ampersand would mark a key. */
        wchar_t label[2 * ARRAYSIZE(one->label)];
        size_t n = 0;
        for (const wchar_t *c = one->label; *c; c++) {
            if (*c == L'&') label[n++] = L'&';
            label[n++] = *c;
        }
        label[n] = 0;
        AppendMenuW(menu, n ? MF_STRING | (one->enabled ? 0 : MF_GRAYED) : MF_SEPARATOR, (UINT_PTR)one->id, n ? label : NULL);
    }
    LeaveCriticalSection(&h->lock);
    /* Without this the menu stays open when the user clicks elsewhere. */
    SetForegroundWindow(h->window);
    int32_t id = TrackPopupMenuEx(menu, TPM_RETURNCMD | TPM_NONOTIFY | TPM_RIGHTBUTTON | (GetSystemMetrics(SM_MENUDROPALIGNMENT) ? TPM_RIGHTALIGN : 0), x, y, h->window, NULL);
    PostMessageW(h->window, WM_NULL, 0, 0);
    DestroyMenu(menu);
    if (id > 0) tell(h, id);
}

static LRESULT CALLBACK on_message(HWND window, UINT message, WPARAM w, LPARAM l) {
    if (message == WM_NCCREATE) SetWindowLongPtrW(window, GWLP_USERDATA, (LONG_PTR)((CREATESTRUCTW *)l)->lpCreateParams);
    struct host *h = (struct host *)GetWindowLongPtrW(window, GWLP_USERDATA);
    if (!h) return DefWindowProcW(window, message, w, l);
    if (message == h->again) {
        show(h, NIM_ADD);
        return 0;
    }
    switch (message) {
    case ON_ICON:
        if (LOWORD(l) == NIN_SELECT || LOWORD(l) == NIN_KEYSELECT || LOWORD(l) == NIN_BALLOONUSERCLICK) tell(h, CLICKED);
        if (LOWORD(l) == WM_CONTEXTMENU) open_menu(h, (short)LOWORD(w), (short)HIWORD(w));
        return 0;
    case ON_LOOK:
        show(h, NIM_MODIFY);
        return 0;
    case ON_OTHER:
        tell(h, CLICKED);
        return 0;
    case ON_NOTE: {
        struct note *note = (struct note *)l;
        NOTIFYICONDATAW n = {.cbSize = sizeof n, .hWnd = window, .uID = 1, .uFlags = NIF_INFO, .dwInfoFlags = NIIF_NONE | NIIF_RESPECT_QUIET_TIME};
        lstrcpynW(n.szInfoTitle, note->title, ARRAYSIZE(n.szInfoTitle));
        lstrcpynW(n.szInfo, note->body, ARRAYSIZE(n.szInfo));
        Shell_NotifyIconW(NIM_MODIFY, &n);
        free(note);
        return 0;
    }
    case WM_SETTINGCHANGE:
        if (l && !lstrcmpW((const wchar_t *)l, L"ImmersiveColorSet")) {
            int dark = wants_dark();
            EnterCriticalSection(&h->lock);
            int changed = h->dark != dark;
            h->dark = dark;
            LeaveCriticalSection(&h->lock);
            if (changed) tell(h, CHANGED);
        }
        return 0;
    case WM_CLOSE:
        DestroyWindow(window);
        return 0;
    case WM_DESTROY: {
        NOTIFYICONDATAW n = {.cbSize = sizeof n, .hWnd = window, .uID = 1};
        Shell_NotifyIconW(NIM_DELETE, &n);
        PostQuitMessage(0);
        return 0;
    }
    }
    return DefWindowProcW(window, message, w, l);
}

static DWORD WINAPI run(void *data) {
    struct host *h = data;
    WNDCLASSW kind = {.lpfnWndProc = on_message, .hInstance = GetModuleHandleW(NULL), .lpszClassName = L"MeetilyBloodTray"};
    RegisterClassW(&kind);
    h->again = RegisterWindowMessageW(L"TaskbarCreated");
    /* Not a message-only window, because those aren't told about the theme or Explorer. */
    h->window = CreateWindowExW(WS_EX_TOOLWINDOW, kind.lpszClassName, h->name, WS_POPUP, 0, 0, 0, 0, NULL, NULL, kind.hInstance, h);
    if (h->window) show(h, NIM_ADD);
    SetEvent(h->ready);
    MSG m;
    while (h->window && GetMessageW(&m, NULL, 0, 0) > 0) {
        TranslateMessage(&m);
        DispatchMessageW(&m);
    }
    return 0;
}

void meetily_desktop_close(uint64_t handle) {
    struct host *h = from(handle);
    if (h->thread) {
        PostMessageW(h->window, WM_CLOSE, 0, 0);
        WaitForSingleObject(h->thread, 5000);
        CloseHandle(h->thread);
    }
    if (h->ready) CloseHandle(h->ready);
    DeleteCriticalSection(&h->lock);
    free(h);
}

/* Copies UTF-8 that fits, or as much of it as does. */
static void widen(wchar_t *to, int size, const uint8_t *text, size_t length) {
    int n = 0;
    for (length = min(length, 4096); length > 0 && !(n = MultiByteToWideChar(CP_UTF8, 0, (const char *)text, (int)length, to, size - 1)); length--) {}
    to[n] = 0;
}

/* Returns 0 when there is no desktop, and `RUNNING` when the app runs already with the data that
 * `name` stands for. That one comes to the front then. */
uint64_t meetily_desktop_open(const uint8_t *name, size_t size) {
    struct host *h = calloc(1, sizeof *h);
    if (!h) return 0;
    /* The end of a long path says more than its start. */
    size_t most = ARRAYSIZE(h->name) - 1;
    widen(h->name, ARRAYSIZE(h->name), size > most ? name + size - most : name, min(size, most));
    HWND other = FindWindowW(L"MeetilyBloodTray", h->name);
    if (other) {
        DWORD process = 0;
        GetWindowThreadProcessId(other, &process);
        AllowSetForegroundWindow(process);
        PostMessageW(other, ON_OTHER, 0, 0);
        free(h);
        return RUNNING;
    }
    InitializeCriticalSection(&h->lock);
    h->dark = wants_dark();
    h->ready = CreateEventW(NULL, TRUE, FALSE, NULL);
    if (h->ready) h->thread = CreateThread(NULL, 0, run, h, 0, NULL);
    if (h->thread) WaitForSingleObject(h->ready, 10000);
    if (h->window) return (uint64_t)(uintptr_t)h;
    meetily_desktop_close((uint64_t)(uintptr_t)h);
    return 0;
}

void meetily_desktop_take_files(HWND window); /* drop_windows.c */

/* Gives the app's window, which is new, the icon that `windows.ps1` puts into the program, because
 * Blood's windows have none, and lets files be dropped on it. */
void meetily_desktop_opened(void) {
    HWND window = NULL;
    while ((window = FindWindowExW(NULL, window, L"BloodUiWindowClass", NULL)) && GetWindowThreadProcessId(window, NULL) != GetCurrentThreadId()) {}
    if (!window) return;
    const int kinds[] = {ICON_BIG, ICON_SMALL}, sizes[] = {GetSystemMetrics(SM_CXICON), GetSystemMetrics(SM_CXSMICON)};
    for (int i = 0; i < 2; i++) {
        HANDLE icon = LoadImageW(GetModuleHandleW(NULL), MAKEINTRESOURCEW(1), IMAGE_ICON, sizes[i], sizes[i], LR_SHARED);
        if (icon) SendMessageW(window, WM_SETICON, (WPARAM)kinds[i], (LPARAM)icon);
    }
    meetily_desktop_take_files(window);
}

/* Returns the next event, or 0 when there is none. */
int32_t meetily_desktop_next(uint64_t handle) {
    struct host *h = from(handle);
    int32_t event = 0;
    EnterCriticalSection(&h->lock);
    if (h->waiting > 0) {
        event = h->events[0];
        memmove(h->events, h->events + 1, sizeof h->events[0] * (size_t)--h->waiting);
    }
    LeaveCriticalSection(&h->lock);
    return event;
}

static int ask(struct host *h, const int *what) {
    EnterCriticalSection(&h->lock);
    int value = *what;
    LeaveCriticalSection(&h->lock);
    return value;
}

int32_t meetily_desktop_dark(uint64_t handle) { return ask(from(handle), &from(handle)->dark); }

int32_t meetily_desktop_tray(uint64_t handle) { return ask(from(handle), &from(handle)->tray); }

/* Replaces the menu. Each line has an id, `+` or `-` for whether it can be chosen, and a label. */
void meetily_desktop_menu(uint64_t handle, const uint8_t *text, size_t size, int32_t recording) {
    struct host *h = from(handle);
    const uint8_t *at = text, *end = at + size;
    EnterCriticalSection(&h->lock);
    h->count = 0;
    while (at < end && h->count < MOST_ITEMS) {
        struct item *i = &h->items[h->count];
        const uint8_t *stop = memchr(at, '\n', (size_t)(end - at));
        if (!stop) break;
        i->id = 0;
        while (at < stop && *at >= '0' && *at <= '9') i->id = i->id * 10 + (*at++ - '0');
        i->enabled = at < stop && *at == '+';
        if (at < stop) at++;
        widen(i->label, ARRAYSIZE(i->label), at, (size_t)(stop - at));
        h->count++;
        at = stop + 1;
    }
    int changed = h->recording != recording;
    h->recording = recording;
    LeaveCriticalSection(&h->lock);
    if (changed) PostMessageW(h->window, ON_LOOK, 0, 0);
}

void meetily_desktop_notify(uint64_t handle, const uint8_t *title, size_t title_size, const uint8_t *body, size_t body_size) {
    struct note *note = calloc(1, sizeof *note);
    if (!note) return;
    widen(note->title, ARRAYSIZE(note->title), title, title_size);
    widen(note->body, ARRAYSIZE(note->body), body, body_size);
    if (!PostMessageW(from(handle)->window, ON_NOTE, 0, (LPARAM)note)) free(note);
}

/* How much memory the computer has in KB, or 0 when it doesn't say. */
uint64_t meetily_desktop_memory(void) {
    MEMORYSTATUSEX m = {.dwLength = sizeof m};
    return GlobalMemoryStatusEx(&m) ? m.ullTotalPhys / 1024 : 0;
}

/* The memory in MB of the best graphics card that Vulkan can use, or 0 without one. Graphics that
 * are part of the processor have hardly any of their own. */
uint64_t meetily_desktop_graphics(void) {
    HMODULE vulkan = LoadLibraryExW(L"vulkan-1.dll", NULL, LOAD_LIBRARY_SEARCH_SYSTEM32);
    if (!vulkan) return 0;
    FreeLibrary(vulkan);
    IDXGIFactory1 *factory = NULL;
    IDXGIAdapter1 *card = NULL;
    SIZE_T most = 0;
    if (FAILED(CreateDXGIFactory1(&IID_IDXGIFactory1, (void **)&factory))) return 0;
    for (UINT i = 0; SUCCEEDED(IDXGIFactory1_EnumAdapters1(factory, i, &card)); i++) {
        DXGI_ADAPTER_DESC1 about;
        if (SUCCEEDED(IDXGIAdapter1_GetDesc1(card, &about)) && !(about.Flags & DXGI_ADAPTER_FLAG_SOFTWARE)) most = max(most, about.DedicatedVideoMemory);
        IDXGIAdapter1_Release(card);
    }
    IDXGIFactory1_Release(factory);
    return most / (1024 * 1024);
}

uint64_t meetily_desktop_bind(uint64_t handle, const uint8_t *name, size_t size) {
    (void)handle, (void)name, (void)size;
    return 0;
}

void meetily_desktop_stay(uint64_t handle) { (void)handle; }

/* Only macOS has these settings. */
int32_t meetily_desktop_privacy(const uint8_t *pane, size_t size) {
    (void)pane, (void)size;
    return 0;
}

static volatile LONG folder_thread;
static volatile LONG folder_closing;

static BOOL CALLBACK close_thread_window(HWND window, LPARAM param) {
    (void)param;
    if (IsWindowVisible(window)) PostMessageW(window, WM_CLOSE, 0, 0);
    return TRUE;
}

/* Lets the user pick a folder, over the app's window. Writes its path into `out` and returns how long
 * it is, 0 when they change their mind, or -1 when it doesn't work. */
int64_t meetily_desktop_folder(const uint8_t *title, size_t title_size, uint8_t *out, size_t room) {
    if (InterlockedCompareExchange(&folder_closing, 0, 0)) return 0;
    wchar_t caption[128];
    widen(caption, ARRAYSIZE(caption), title, title_size);
    HWND front = GetForegroundWindow();
    DWORD process = 0;
    if (front) GetWindowThreadProcessId(front, &process);
    if (FAILED(CoInitializeEx(NULL, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE))) return -1;
    int64_t length = -1;
    IFileOpenDialog *dialog = NULL;
    IShellItem *item = NULL;
    PWSTR path = NULL;
    FILEOPENDIALOGOPTIONS options = 0;
    if (FAILED(CoCreateInstance(&CLSID_FileOpenDialog, NULL, CLSCTX_INPROC_SERVER, &IID_IFileOpenDialog, (void **)&dialog))) goto done;
    IFileOpenDialog_GetOptions(dialog, &options);
    if (FAILED(IFileOpenDialog_SetOptions(dialog, options | FOS_PICKFOLDERS | FOS_FORCEFILESYSTEM | FOS_PATHMUSTEXIST | FOS_NOCHANGEDIR))) goto done;
    IFileOpenDialog_SetTitle(dialog, caption);
    InterlockedExchange(&folder_thread, (LONG)GetCurrentThreadId());
    if (InterlockedCompareExchange(&folder_closing, 0, 0)) {
        length = 0;
        goto clear_thread;
    }
    HRESULT shown = IFileOpenDialog_Show(dialog, process == GetCurrentProcessId() ? front : NULL);
    if (shown == HRESULT_FROM_WIN32(ERROR_CANCELLED) || InterlockedCompareExchange(&folder_closing, 0, 0)) length = 0;
    if (FAILED(shown) || InterlockedCompareExchange(&folder_closing, 0, 0) || FAILED(IFileOpenDialog_GetResult(dialog, &item)) || FAILED(IShellItem_GetDisplayName(item, SIGDN_FILESYSPATH, &path))) goto clear_thread;
    int written = WideCharToMultiByte(CP_UTF8, 0, path, (int)wcslen(path), (char *)out, (int)room, NULL, NULL);
    if (written > 0) length = written;
clear_thread:
    InterlockedExchange(&folder_thread, 0);
done:
    if (path) CoTaskMemFree(path);
    if (item) IShellItem_Release(item);
    if (dialog) IFileOpenDialog_Release(dialog);
    CoUninitialize();
    return length;
}

void meetily_desktop_dismiss_folder(void) {
    InterlockedExchange(&folder_closing, 1);
    DWORD tid = (DWORD)InterlockedCompareExchange(&folder_thread, 0, 0);
    if (tid) EnumThreadWindows(tid, close_thread_window, 0);
}
