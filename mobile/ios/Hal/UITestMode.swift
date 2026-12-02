import SwiftUI

/// Debug builds launched by the UI tests (`HAL_UI_TEST=1` in the launch
/// environment). Release builds never are.
enum UITestMode {
    #if DEBUG
        static let active = ProcessInfo.processInfo.environment["HAL_UI_TEST"] == "1"
    #else
        static let active = false
    #endif
}

extension View {
    /// An accessibility value only the UI tests see: VoiceOver users never
    /// hear it.
    @ViewBuilder func uiTestValue(_ value: @autoclosure () -> String) -> some View {
        if UITestMode.active { accessibilityValue(value()) } else { self }
    }
}
