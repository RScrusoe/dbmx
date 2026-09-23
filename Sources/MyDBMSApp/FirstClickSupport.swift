import AppKit
import ObjectiveC

/// Makes one click work even when the click activates the app (e.g. cursor
/// arriving from another display). AppKit eats the activation click unless
/// the hit view accepts first mouse; SwiftUI hosting views decline by
/// default, so table selection needed a second click and every control felt
/// sluggish to register. Accepting first mouse process-wide matches
/// Finder/Xcode behavior for this kind of pro tool.
@MainActor
enum FirstClickSupport {
    private static var didEnable = false

    static func enable() {
        guard !didEnable else { return }
        didEnable = true
        let cls: AnyClass = NSView.self
        guard
            let original = class_getInstanceMethod(cls, #selector(NSView.acceptsFirstMouse(for:))),
            let replacement = class_getInstanceMethod(cls, #selector(NSView.mydbms_acceptsFirstMouse(for:)))
        else { return }
        method_exchangeImplementations(original, replacement)
    }
}

extension NSView {
    @objc func mydbms_acceptsFirstMouse(for event: NSEvent?) -> Bool { true }
}
