/* Files that are dropped on the app's window, for `desktop.blood`. Blood's windows take none. The
 * thread that the window belongs to does everything here. */
#define COBJMACROS
#define WIN32_LEAN_AND_MEAN
#include <windows.h>
#include <ole2.h>
#include <shellapi.h>
#include <stdint.h>
#include <stdlib.h>

#define OVER 1
#define AWAY 2
#define DROPPED 3

static int usable, over, told;
static wchar_t *files; /* what was dropped, a path on each line */

static FORMATETC wanted = {CF_HDROP, NULL, DVASPECT_CONTENT, -1, TYMED_HGLOBAL};

static HRESULT STDMETHODCALLTYPE query(IDropTarget *t, REFIID id, void **out) {
    int known = IsEqualIID(id, &IID_IUnknown) || IsEqualIID(id, &IID_IDropTarget);
    *out = known ? t : NULL;
    return known ? S_OK : E_NOINTERFACE;
}

/* There is one, which stays. */
static ULONG STDMETHODCALLTYPE hold(IDropTarget *t) { (void)t; return 1; }

static HRESULT STDMETHODCALLTYPE enter(IDropTarget *t, IDataObject *data, DWORD keys, POINTL at, DWORD *effect) {
    (void)t, (void)keys, (void)at;
    usable = (*effect & DROPEFFECT_COPY) && IDataObject_QueryGetData(data, &wanted) == S_OK;
    over = usable;
    *effect = usable ? DROPEFFECT_COPY : DROPEFFECT_NONE;
    return S_OK;
}

static HRESULT STDMETHODCALLTYPE move(IDropTarget *t, DWORD keys, POINTL at, DWORD *effect) {
    (void)t, (void)keys, (void)at;
    *effect = usable ? DROPEFFECT_COPY : DROPEFFECT_NONE;
    return S_OK;
}

static HRESULT STDMETHODCALLTYPE leave(IDropTarget *t) {
    (void)t;
    over = usable = 0;
    return S_OK;
}

static wchar_t *names(HDROP drop) {
    UINT count = DragQueryFileW(drop, 0xFFFFFFFF, NULL, 0);
    size_t size = 1;
    for (UINT i = 0; i < count; i++) size += DragQueryFileW(drop, i, NULL, 0) + 1;
    wchar_t *text = calloc(size, sizeof *text), *at = text;
    for (UINT i = 0; text && i < count; i++) {
        at += DragQueryFileW(drop, i, at, (UINT)(size - (size_t)(at - text)));
        *at++ = L'\n';
    }
    if (text) *at = 0;
    return text;
}

static HRESULT STDMETHODCALLTYPE drop(IDropTarget *t, IDataObject *data, DWORD keys, POINTL at, DWORD *effect) {
    STGMEDIUM medium;
    move(t, keys, at, effect);
    if (usable && SUCCEEDED(IDataObject_GetData(data, &wanted, &medium))) {
        free(files);
        files = names((HDROP)medium.hGlobal);
        ReleaseStgMedium(&medium);
    }
    return leave(t);
}

static IDropTargetVtbl how = {query, hold, hold, enter, move, leave, drop};
static IDropTarget target = {&how};

/* Lets files be dropped on a new window. */
void meetily_desktop_take_files(HWND window) {
    over = usable = 0;
    if (SUCCEEDED(OleInitialize(NULL))) RegisterDragDrop(window, &target);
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
    int length = (int)wcslen(files), size = WideCharToMultiByte(CP_UTF8, 0, files, length, NULL, 0, NULL, NULL);
    if ((uint64_t)size <= room) {
        WideCharToMultiByte(CP_UTF8, 0, files, length, (char *)out, size, NULL, NULL);
        free(files);
        files = NULL;
    }
    return (uint64_t)size;
}
