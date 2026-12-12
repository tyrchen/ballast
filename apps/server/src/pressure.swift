// Dispatch sends a wake-up only. The Rust policy independently verifies the current level.
import Dispatch
import Darwin

let source = DispatchSource.makeMemoryPressureSource(eventMask: [.normal, .warning, .critical], queue: .main)
func wake() {
    if putchar(10) == EOF || fflush(stdout) != 0 { exit(0) }
}
source.setEventHandler(handler: wake)
source.resume()
let input = DispatchSource.makeReadSource(fileDescriptor: STDIN_FILENO, queue: .main)
input.setEventHandler { exit(0) }
input.resume()
wake()
dispatchMain()
