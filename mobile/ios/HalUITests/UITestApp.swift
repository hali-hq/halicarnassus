import XCTest

extension XCUIApplication {
    /// The app as every UI test launches it: in its UI-test mode (debug
    /// builds: the pulsing dots hold still, and test-only accessibility
    /// values are set).
    static func underTest() -> XCUIApplication {
        let app = XCUIApplication()
        app.launchEnvironment["HAL_UI_TEST"] = "1"
        return app
    }
}
