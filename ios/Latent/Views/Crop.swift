import SwiftUI

/// Draggable crop rectangle over the full (uncropped) frame. Coordinates are the
/// normalised `latent-edit/v1` crop: fractions of the oriented frame.
struct CropOverlay: View {
    @Binding var crop: EditParams.Crop
    let aspect: Double?
    let onCommit: () -> Void
    @State private var start: EditParams.Crop?

    private let minSize = 0.05

    var body: some View {
        GeometryReader { g in
            let W = g.size.width, H = g.size.height
            let r = CGRect(x: crop.x * W, y: crop.y * H, width: crop.w * W, height: crop.h * H)
            ZStack(alignment: .topLeading) {
                // Dim outside the crop.
                Path { p in
                    p.addRect(CGRect(origin: .zero, size: g.size))
                    p.addRect(r)
                }
                .fill(Color.black.opacity(0.55), style: FillStyle(eoFill: true))
                .allowsHitTesting(false)

                // Rule of thirds + border; dragging inside moves the rectangle.
                ZStack {
                    Rectangle().stroke(Color.white, lineWidth: 1.5)
                    Path { p in
                        for i in 1...2 {
                            let fx = r.width * CGFloat(i) / 3, fy = r.height * CGFloat(i) / 3
                            p.move(to: CGPoint(x: fx, y: 0)); p.addLine(to: CGPoint(x: fx, y: r.height))
                            p.move(to: CGPoint(x: 0, y: fy)); p.addLine(to: CGPoint(x: r.width, y: fy))
                        }
                    }
                    .stroke(Color.white.opacity(0.35), lineWidth: 0.75)
                }
                .frame(width: r.width, height: r.height)
                .contentShape(Rectangle())
                .offset(x: r.minX, y: r.minY)
                .gesture(DragGesture()
                    .onChanged { v in
                        let s = start ?? crop
                        start = s
                        crop.x = min(max(0, s.x + v.translation.width / W), 1 - s.w)
                        crop.y = min(max(0, s.y + v.translation.height / H), 1 - s.h)
                    }
                    .onEnded { _ in start = nil; onCommit() })

                ForEach(Corner.allCases, id: \.self) { c in
                    handle
                        .position(x: c.isLeft ? r.minX : r.maxX, y: c.isTop ? r.minY : r.maxY)
                        .gesture(DragGesture()
                            .onChanged { v in drag(c, v.translation, W, H) }
                            .onEnded { _ in start = nil; onCommit() })
                }
            }
        }
    }

    private var handle: some View {
        Circle().fill(Color.white).frame(width: 18, height: 18).shadow(radius: 2)
            .frame(width: 44, height: 44).contentShape(Rectangle())
    }

    enum Corner: CaseIterable { case tl, tr, bl, br
        var isLeft: Bool { self == .tl || self == .bl }
        var isTop: Bool { self == .tl || self == .tr }
    }

    private func drag(_ c: Corner, _ t: CGSize, _ W: CGFloat, _ H: CGFloat) {
        let s = start ?? crop
        start = s
        var x0 = s.x, y0 = s.y, x1 = s.x + s.w, y1 = s.y + s.h
        let dx = t.width / W, dy = t.height / H
        if c.isLeft { x0 = min(max(0, x0 + dx), x1 - minSize) } else { x1 = max(min(1, x1 + dx), x0 + minSize) }
        if c.isTop { y0 = min(max(0, y0 + dy), y1 - minSize) } else { y1 = max(min(1, y1 + dy), y0 + minSize) }
        crop = EditParams.Crop(x: x0, y: y0, w: x1 - x0, h: y1 - y0)
    }
}

/// Aspect presets and reset for the crop tool.
struct CropControls: View {
    @Binding var crop: EditParams.Crop
    let sourceAspect: Double
    let onCommit: () -> Void

    private let presets: [(String, Double?)] = [("Original", nil), ("1:1", 1), ("4:5", 4.0 / 5.0), ("3:2", 3.0 / 2.0), ("16:9", 16.0 / 9.0)]

    var body: some View {
        VStack(spacing: 10) {
            ScrollView(.horizontal, showsIndicators: false) {
                HStack {
                    ForEach(presets, id: \.0) { p in
                        Button(p.0) { apply(p.1) }.buttonStyle(.bordered).controlSize(.small)
                    }
                }
            }
            HStack {
                Text(String(format: "x %.2f  y %.2f  w %.2f  h %.2f", crop.x, crop.y, crop.w, crop.h))
                    .font(.caption.monospacedDigit()).foregroundStyle(.secondary)
                Spacer()
                Button("Reset crop") { crop = .init(); onCommit() }.controlSize(.small).disabled(crop.isFull)
            }
        }
        .frame(minHeight: 88)
    }

    /// Largest centred rectangle of the requested pixel aspect inside the current crop's
    /// centre, expressed in normalised (frame-relative) units.
    private func apply(_ target: Double?) {
        guard let a = target else { crop = .init(); onCommit(); return }
        // Normalised width/height ratio that yields pixel aspect `a`: (w*SW)/(h*SH) = a.
        let k = a / sourceAspect
        var w = 1.0, h = 1.0
        if k < 1 { w = k } else { h = 1 / k }
        let cx = crop.x + crop.w / 2, cy = crop.y + crop.h / 2
        let x = min(max(0, cx - w / 2), 1 - w), y = min(max(0, cy - h / 2), 1 - h)
        crop = .init(x: x, y: y, w: w, h: h)
        onCommit()
    }
}
