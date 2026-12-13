import Foundation
import CoreGraphics
import SwiftUI

/// Latest-wins background renderer: while a render runs, newer requests replace the queued
/// one, so dragging a slider never builds a backlog.
final class LiveRenderer: ObservableObject, @unchecked Sendable {
    @Published private(set) var image: CGImage?
    @Published private(set) var error: String?
    @Published private(set) var lastMillis: Double = 0

    private let core: Core
    private let asset: String
    private let queue = DispatchQueue(label: "latent.render", qos: .userInteractive)
    private let lock = NSLock()
    private var pending: (EditParams, Int, Int)?
    private var running = false

    init(core: Core, asset: String) {
        self.core = core
        self.asset = asset
    }

    func request(_ params: EditParams, maxWidth: Int, maxHeight: Int) {
        lock.lock()
        pending = (params, maxWidth, maxHeight)
        let start = !running
        running = true
        lock.unlock()
        if start { queue.async { self.drain() } }
    }

    private func drain() {
        while true {
            lock.lock()
            guard let job = pending else {
                running = false
                lock.unlock()
                return
            }
            pending = nil
            lock.unlock()
            let t0 = CFAbsoluteTimeGetCurrent()
            do {
                let img = try core.render(asset: asset, params: job.0, maxWidth: job.1, maxHeight: job.2)
                let ms = (CFAbsoluteTimeGetCurrent() - t0) * 1000
                DispatchQueue.main.async {
                    self.image = img
                    self.error = nil
                    self.lastMillis = ms
                }
            } catch {
                DispatchQueue.main.async { self.error = error.localizedDescription }
            }
        }
    }
}

/// Small cache of library thumbnails rendered from smart previews with current edits.
final class ThumbnailCache: @unchecked Sendable {
    static let shared = ThumbnailCache()
    private let cache = NSCache<NSString, CGImageBox>()
    private let queue = DispatchQueue(label: "latent.thumbs", qos: .utility)

    final class CGImageBox { let image: CGImage; init(_ i: CGImage) { image = i } }

    func image(core: Core, asset: Asset, size: Int, completion: @escaping (CGImage?) -> Void) {
        let key = "\(asset.asset_id)|\(asset.params)|\(size)" as NSString
        if let hit = cache.object(forKey: key) { completion(hit.image); return }
        queue.async {
            let img = try? core.render(asset: asset.asset_id, params: asset.editParams, maxWidth: size, maxHeight: size)
            if let img { self.cache.setObject(CGImageBox(img), forKey: key) }
            DispatchQueue.main.async { completion(img) }
        }
    }
}
