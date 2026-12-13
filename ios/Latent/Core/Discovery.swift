import Foundation
import Network

/// A Mac advertising `_latent-sync._tcp` on the local network.
struct DiscoveredMac: Identifiable, Hashable {
    let name: String
    let endpoint: NWEndpoint
    var id: String { name }
}

/// Bonjour browsing and resolution. Discovery only finds candidates; trust comes from
/// pairing (the code typed on the Mac) and the pinned Mac key.
final class Discovery: ObservableObject {
    @Published private(set) var macs: [DiscoveredMac] = []
    @Published private(set) var state: String = "idle"
    private var browser: NWBrowser?

    func start() {
        guard browser == nil else { return }
        let b = NWBrowser(for: .bonjour(type: "_latent-sync._tcp", domain: nil), using: .tcp)
        b.stateUpdateHandler = { [weak self] s in
            DispatchQueue.main.async {
                switch s {
                case .ready: self?.state = "searching"
                case .failed(let e): self?.state = "failed: \(e)"
                case .waiting(let e): self?.state = "waiting: \(e)"
                default: break
                }
            }
        }
        b.browseResultsChangedHandler = { [weak self] results, _ in
            let found = results.compactMap { r -> DiscoveredMac? in
                if case let .service(name, _, _, _) = r.endpoint { return DiscoveredMac(name: name, endpoint: r.endpoint) }
                return nil
            }
            DispatchQueue.main.async { self?.macs = found.sorted { $0.name < $1.name } }
        }
        b.start(queue: .global(qos: .userInitiated))
        browser = b
    }

    func stop() {
        browser?.cancel()
        browser = nil
    }

    /// Resolve a Bonjour service to "ipv4:port" by opening (and immediately closing) a TCP
    /// connection; the Rust core then dials that address itself.
    static func resolve(_ endpoint: NWEndpoint, timeout: TimeInterval = 6) async throws -> String {
        let params = NWParameters.tcp
        let conn = NWConnection(to: endpoint, using: params)
        return try await withCheckedThrowingContinuation { cont in
            let lock = NSLock()
            var finished = false
            let finish: (Result<String, Error>) -> Void = { r in
                lock.lock()
                if finished {
                    lock.unlock()
                    return
                }
                finished = true
                lock.unlock()
                conn.stateUpdateHandler = nil
                conn.cancel()
                cont.resume(with: r)
            }
            conn.stateUpdateHandler = { s in
                switch s {
                case .ready:
                    if case let .hostPort(host, port)? = conn.currentPath?.remoteEndpoint {
                        var h = "\(host)"
                        if let pct = h.firstIndex(of: "%") { h = String(h[..<pct]) }
                        // IPv6 literals need brackets before a port is appended.
                        let literal = h.contains(":") ? "[\(h)]" : h
                        finish(.success("\(literal):\(port.rawValue)"))
                    } else {
                        finish(.failure(CoreError(kind: "network", message: "could not resolve the Mac's address")))
                    }
                case .failed(let e): finish(.failure(e))
                default: break
                }
            }
            conn.start(queue: .global(qos: .userInitiated))
            DispatchQueue.global().asyncAfter(deadline: .now() + timeout) {
                finish(.failure(CoreError(kind: "network", message: "timed out resolving the Mac")))
            }
        }
    }
}
