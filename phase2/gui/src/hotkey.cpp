#include "hotkey.h"

#include <QSocketNotifier>
#include <QString>
#include <X11/Xlib.h>
#include <X11/keysym.h>

namespace {
int g_lastXError = 0;

int recordXError(Display *, XErrorEvent *event)
{
    g_lastXError = event ? event->error_code : 1;
    return 0;
}

const unsigned int kBaseModifiers = ControlMask | Mod1Mask; // Ctrl + Alt
}

Hotkey::Hotkey(QObject *parent)
    : QObject(parent)
{
}

Hotkey::~Hotkey()
{
    Display *display = static_cast<Display *>(m_display);
    if (display) {
        if (m_registered && m_keycode != 0) {
            const unsigned int lockMasks[] = {0, LockMask, Mod2Mask, LockMask | Mod2Mask};
            for (unsigned int lock : lockMasks) {
                XUngrabKey(display, m_keycode, kBaseModifiers | lock, m_root);
            }
            XSync(display, False);
        }
        delete m_notifier;
        m_notifier = nullptr;
        XCloseDisplay(display);
        m_display = nullptr;
    }
}

bool Hotkey::registerHotkey(QString *error)
{
    Display *display = XOpenDisplay(nullptr);
    if (!display) {
        if (error) *error = QStringLiteral("未检测到 X11 DISPLAY，全局快捷键不可用");
        return false;
    }
    m_display = display;
    m_root = DefaultRootWindow(display);
    m_keycode = XKeysymToKeycode(display, XK_F);
    if (m_keycode == 0) {
        if (error) *error = QStringLiteral("无法解析快捷键按键");
        return false;
    }

    g_lastXError = 0;
    XErrorHandler oldHandler = XSetErrorHandler(recordXError);
    const unsigned int lockMasks[] = {0, LockMask, Mod2Mask, LockMask | Mod2Mask};
    for (unsigned int lock : lockMasks) {
        XGrabKey(display,
                 m_keycode,
                 kBaseModifiers | lock,
                 m_root,
                 True,
                 GrabModeAsync,
                 GrabModeAsync);
    }
    XSync(display, False);
    XSetErrorHandler(oldHandler);
    if (g_lastXError != 0) {
        if (error) *error = QStringLiteral("快捷键 Ctrl+Alt+F 已被其他程序占用");
        return false;
    }
    m_registered = true;
    m_notifier = new QSocketNotifier(ConnectionNumber(display), QSocketNotifier::Read, this);
    connect(m_notifier, &QSocketNotifier::activated, this, &Hotkey::onReadable);
    return true;
}

void Hotkey::onReadable()
{
    Display *display = static_cast<Display *>(m_display);
    if (!display) {
        return;
    }
    while (XPending(display) > 0) {
        XEvent event;
        XNextEvent(display, &event);
        if (event.type == KeyPress) {
            emit activated();
        }
    }
}
