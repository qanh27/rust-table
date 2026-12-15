// Drives a window with real HID events (keys go through the active input method,
// so IME composition is exercised), for spikes and manual perf checks.
// Build: swiftc -O -o target/ui-drive dev/ui-drive.swift
// Usage: target/ui-drive <window owner substring> <cmd> <args>... where cmd is
//   dbl R C | click R C | move R C   grid cell R,C (28 pt title bar, 26 pt header
//                                    and rows, 180 pt columns: the spike_edit layout)
//   at X Y                           click at X,Y points from the window's top left
//   key CODE [cmd] [shift]           virtual key code (36 return, 48 tab, 53 esc,
//                                    125/126 down/up, 9 v, 6 z)
//   type WORD                        lower-case ASCII letters and spaces
//   src INPUT-SOURCE-ID              e.g. com.apple.inputmethod.VietnameseTelex,
//                                    com.apple.keylayout.US (switch back after!)
//   sleep MS | shot PNG              wait; capture the window
// Needs Accessibility permission for the terminal (System Settings > Privacy).
import CoreGraphics
import Carbon
import Foundation
var a = Array(CommandLine.arguments.dropFirst()); let owner = a.removeFirst()
let list = CGWindowListCopyWindowInfo([.optionOnScreenOnly], kCGNullWindowID) as! [[String: Any]]
var b = CGRect.zero; var wid = 0
for w in list { if let o = w[kCGWindowOwnerName as String] as? String, o.contains(owner), (w[kCGWindowLayer as String] as? Int) == 0 { b = CGRect(dictionaryRepresentation: w[kCGWindowBounds as String] as! CFDictionary)!; wid = w[kCGWindowNumber as String] as! Int; break } }
if wid == 0 { print("no window"); exit(1) }
func pt(_ r: Int, _ c: Int) -> CGPoint { CGPoint(x: b.minX + CGFloat(c) * 180 + 60, y: b.minY + 28 + 26 + CGFloat(r) * 26 + 13) }
func mouse(_ t: CGEventType, _ p: CGPoint, _ clicks: Int64 = 1) { let e = CGEvent(mouseEventSource: nil, mouseType: t, mouseCursorPosition: p, mouseButton: .left)!; e.setIntegerValueField(.mouseEventClickState, value: clicks); e.post(tap: .cghidEventTap); usleep(20000) }
func key(_ code: Int, _ flags: CGEventFlags = []) { for down in [true, false] { let e = CGEvent(keyboardEventSource: nil, virtualKey: CGKeyCode(code), keyDown: down)!; e.flags = flags; e.post(tap: .cghidEventTap); usleep(25000) } ; usleep(40000) }
let codes: [Character: Int] = ["a":0,"s":1,"d":2,"f":3,"h":4,"g":5,"z":6,"x":7,"c":8,"v":9,"b":11,"q":12,"w":13,"e":14,"r":15,"y":16,"t":17,"o":31,"u":32,"i":34,"p":35,"l":37,"j":38,"k":40,"n":45,"m":46," ":49]
while !a.isEmpty {
  let cmd = a.removeFirst()
  switch cmd {
  case "dbl": let p = pt(Int(a.removeFirst())!, Int(a.removeFirst())!); mouse(.mouseMoved, p); mouse(.leftMouseDown, p, 1); mouse(.leftMouseUp, p, 1); mouse(.leftMouseDown, p, 2); mouse(.leftMouseUp, p, 2); usleep(250000)
  case "click": let p = pt(Int(a.removeFirst())!, Int(a.removeFirst())!); mouse(.mouseMoved, p); mouse(.leftMouseDown, p); mouse(.leftMouseUp, p); usleep(250000)
  case "at": let p = CGPoint(x: b.minX + CGFloat(Double(a.removeFirst())!), y: b.minY + CGFloat(Double(a.removeFirst())!)); mouse(.mouseMoved, p); mouse(.leftMouseDown, p); mouse(.leftMouseUp, p); usleep(250000)
  case "move": let p = pt(Int(a.removeFirst())!, Int(a.removeFirst())!); mouse(.mouseMoved, p); usleep(300000)
  case "key": let c = Int(a.removeFirst())!; var f: CGEventFlags = []; while let m = a.first, ["cmd","shift"].contains(m) { a.removeFirst(); f.insert(m == "cmd" ? .maskCommand : .maskShift) }; key(c, f)
  case "type": for ch in a.removeFirst() { key(codes[ch]!) }
  case "src": let id = a.removeFirst(); let srcs = TISCreateInputSourceList(nil, false).takeRetainedValue() as! [TISInputSource]
    for s in srcs { let p = TISGetInputSourceProperty(s, kTISPropertyInputSourceID); let sid = Unmanaged<CFString>.fromOpaque(p!).takeUnretainedValue() as String; if sid == id { print("select \(sid):", TISSelectInputSource(s)); break } }; usleep(300000)
  case "sleep": usleep(UInt32(Int(a.removeFirst())! * 1000))
  case "shot": let path = a.removeFirst(); let t = Process(); t.launchPath = "/usr/sbin/screencapture"; t.arguments = ["-x", "-o", "-l", String(wid), path]; t.launch(); t.waitUntilExit()
  default: print("unknown \(cmd)"); exit(2)
  }
}
