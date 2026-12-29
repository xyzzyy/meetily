/* The dialog of Windows for picking a file, for `sound.blood`. Other systems have none that a program
 * without a window toolkit can open. */
#include <stdint.h>

/* Only the dialog of macOS needs this. */
void meetily_files_dismiss(void) {}

#define NONE 0    /* the user changed their mind */
#define BROKEN (-1)
#define ABSENT (-2)

#ifdef _WIN32
#define COBJMACROS
#define WIN32_LEAN_AND_MEAN
#include <windows.h>
#include <objbase.h>
#include <shobjidl.h>

/* The app's window, so that the dialog opens over it. */
static HWND owner(void) {
    HWND front = GetForegroundWindow();
    DWORD process = 0;
    if (front) GetWindowThreadProcessId(front, &process);
    return process == GetCurrentProcessId() ? front : NULL;
}

/* Writes the path into `out` as UTF-8 and returns how long it is. `kinds` is like `*.mp3;*.wav`. */
int64_t meetily_files_choose(const uint8_t *title, uint64_t title_len, const uint8_t *kinds, uint64_t kinds_len, uint8_t *out, uint64_t out_len) {
    wchar_t caption[128] = L"", pattern[256] = L"";
    MultiByteToWideChar(CP_UTF8, 0, (const char *)title, (int)title_len, caption, 127);
    MultiByteToWideChar(CP_UTF8, 0, (const char *)kinds, (int)kinds_len, pattern, 255);
    HRESULT entered = CoInitializeEx(NULL, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE);
    if (FAILED(entered)) return BROKEN;
    int64_t length = BROKEN;
    IFileOpenDialog *dialog = NULL;
    IShellItem *item = NULL;
    PWSTR path = NULL;
    COMDLG_FILTERSPEC types[] = {{L"Audio", pattern}, {L"All files", L"*.*"}};
    FILEOPENDIALOGOPTIONS options = 0;
    if (FAILED(CoCreateInstance(&CLSID_FileOpenDialog, NULL, CLSCTX_INPROC_SERVER, &IID_IFileOpenDialog, (void **)&dialog))) goto done;
    IFileOpenDialog_GetOptions(dialog, &options);
    IFileOpenDialog_SetOptions(dialog, options | FOS_FORCEFILESYSTEM | FOS_FILEMUSTEXIST | FOS_NOCHANGEDIR);
    IFileOpenDialog_SetTitle(dialog, caption);
    IFileOpenDialog_SetFileTypes(dialog, 2, types);
    HRESULT shown = IFileOpenDialog_Show(dialog, owner());
    if (shown == HRESULT_FROM_WIN32(ERROR_CANCELLED)) length = NONE;
    if (FAILED(shown) || FAILED(IFileOpenDialog_GetResult(dialog, &item)) || FAILED(IShellItem_GetDisplayName(item, SIGDN_FILESYSPATH, &path))) goto done;
    int written = WideCharToMultiByte(CP_UTF8, 0, path, (int)wcslen(path), (char *)out, (int)out_len, NULL, NULL);
    if (written > 0) length = written;
done:
    if (path) CoTaskMemFree(path);
    if (item) IShellItem_Release(item);
    if (dialog) IFileOpenDialog_Release(dialog);
    CoUninitialize();
    return length;
}
#else
int64_t meetily_files_choose(const uint8_t *title, uint64_t title_len, const uint8_t *kinds, uint64_t kinds_len, uint8_t *out, uint64_t out_len) {
    (void)title, (void)title_len, (void)kinds, (void)kinds_len, (void)out, (void)out_len;
    return ABSENT;
}
#endif
