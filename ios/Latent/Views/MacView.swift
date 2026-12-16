import SwiftUI

/// Pairing, sync status, conflicts and this device's identity.
struct MacView: View {
    @EnvironmentObject var model: AppModel
    @Environment(\.dismiss) private var dismiss
    @StateObject private var discovery = Discovery()
    @State private var manualAddress = ""
    @State private var pairing: PairingState = .idle
    @State private var confirmForgetId: String?
    @State private var reconnectError: String?

    enum PairingState: Equatable {
        case idle, connecting(String), showCode(String, String), failed(String)
    }

    private var pairedServers: [ServerInfo] {
        let listed = model.status?.servers ?? []
        if listed.isEmpty, let s = model.status?.server { return [s] }
        return listed
    }

    var body: some View {
        NavigationStack {
            Form {
                if !pairedServers.isEmpty {
                    pairedSection
                }
                pairSection
                if !model.conflicts.isEmpty { conflictSection }
                Section("This iPhone") {
                    LabeledContent("Name", value: model.status?.device_name ?? "—")
                    LabeledContent("Key", value: model.status?.fingerprint ?? "—").font(.footnote.monospaced())
                    LabeledContent("Edits waiting to send", value: "\(model.pendingEdits)")
                    LabeledContent("Display output", value: model.displayColorSpace.label)
                    LabeledContent("Renderer", value: model.status?.renderer ?? "—").font(.footnote)
                    if let abi = model.status?.abi {
                        LabeledContent("Core ABI", value: "v\(abi)").font(.footnote)
                    }
                }
            }
            .navigationTitle("Mac")
            .navigationBarTitleDisplayMode(.inline)
            .toolbar { ToolbarItem(placement: .confirmationAction) { Button("Done") { dismiss() } } }
            .onAppear { discovery.start() }
            .onDisappear { discovery.stop() }
            .task { await autoPairIfRequested() }
            .confirmationDialog(
                "Forget this Mac?",
                isPresented: Binding(
                    get: { confirmForgetId != nil },
                    set: { if !$0 { confirmForgetId = nil } }
                )
            ) {
                Button("Forget", role: .destructive) {
                    if let id = confirmForgetId { model.forgetMac(id: id) }
                    confirmForgetId = nil
                }
                Button("Cancel", role: .cancel) { confirmForgetId = nil }
            } message: {
                Text("Downloaded previews and unsent edits stay on this iPhone. To sync again you will need to pair again.")
            }
        }
    }

    private var pairedSection: some View {
        Section {
            ForEach(pairedServers) { s in
                VStack(alignment: .leading, spacing: 8) {
                    HStack {
                        Text(s.server_name).font(.body.weight(.semibold))
                        if s.active || model.status?.server?.server_id == s.server_id {
                            Text("Active").font(.caption).foregroundStyle(.secondary)
                                .padding(.horizontal, 6).padding(.vertical, 2)
                                .background(.quaternary, in: Capsule())
                        }
                        Spacer()
                    }
                    Text(s.fingerprint).font(.footnote.monospaced()).foregroundStyle(.secondary)
                    if !s.address.isEmpty {
                        Text(s.address).font(.footnote.monospacedDigit()).foregroundStyle(.secondary)
                    }
                    HStack {
                        if !(s.active || model.status?.server?.server_id == s.server_id) {
                            Button("Make active") { model.switchMac(id: s.server_id) }
                                .buttonStyle(.bordered).controlSize(.small)
                        } else {
                            Button("Sync now") { model.syncNow() }
                                .buttonStyle(.bordered).controlSize(.small)
                            if let discovered = discovery.macs.first(where: { $0.name == s.server_name }) {
                                Button("Refresh LAN") {
                                    Task { await reconnect(mac: discovered) }
                                }
                                .buttonStyle(.bordered).controlSize(.small)
                            }
                        }
                        Button("Forget", role: .destructive) { confirmForgetId = s.server_id }
                            .buttonStyle(.bordered).controlSize(.small)
                    }
                }
                .padding(.vertical, 4)
            }
            if let r = model.lastReport, model.status?.server != nil {
                LabeledContent("Last sync", value: "sent \(r.pushed), received \(r.pulled), previews \(r.previews_completed)")
            }
            if let reconnectError {
                Label(reconnectError, systemImage: "exclamationmark.triangle")
                    .font(.footnote)
                    .foregroundStyle(.orange)
            }
        } header: { Text("Paired Macs") } footer: {
            Text("Every connection is end-to-end encrypted (Noise XX). Only the active Mac receives sync; other Macs keep their previews on this iPhone.")
        }
    }

    @ViewBuilder private var pairSection: some View {
        switch pairing {
        case .showCode(let code, let mac):
            Section {
                VStack(spacing: 12) {
                    Text("Enter this request ID and code on \(mac)").font(.headline)
                    Text(code).lineLimit(1).minimumScaleFactor(0.45)
                        .font(.system(size: 44, weight: .semibold, design: .monospaced))
                        .accessibilityLabel("Request ID and pairing code \(code)")
                    Text("On the Mac, run:\nlatent-syncd approve \(code)")
                        .font(.footnote.monospaced()).multilineTextAlignment(.center).foregroundStyle(.secondary)
                    ProgressView("Waiting for approval on the Mac")
                }
                .frame(maxWidth: .infinity).padding(.vertical, 8)
            } footer: {
                Text("Check the request ID on your Mac and type the six-digit code shown here.")
            }
        default:
            Section {
                if discovery.macs.isEmpty {
                    HStack { ProgressView(); Text("Looking for Latent on this network…").foregroundStyle(.secondary) }
                }
                ForEach(discovery.macs) { mac in
                    Button { Task { await pair(mac: mac) } } label: {
                        Label(mac.name, systemImage: "desktopcomputer")
                    }
                    .disabled(pairing != .idle && !isFailed)
                }
            } header: {
                Text(pairedServers.isEmpty ? "Macs nearby" : "Pair another Mac")
            } footer: {
                Text("Start `latent-syncd serve` on your Mac. Pairing needs your approval on the Mac; no account, no internet.")
            }
            Section("Or enter an address") {
                TextField("192.168.1.20:47811", text: $manualAddress)
                    .textInputAutocapitalization(.never).autocorrectionDisabled().keyboardType(.numbersAndPunctuation)
                Button("Pair") { Task { await pair(address: manualAddress, label: manualAddress) } }
                    .disabled(manualAddress.isEmpty)
            }
            if case .connecting(let what) = pairing {
                Section { HStack { ProgressView(); Text("Connecting to \(what)…") } }
            }
            if case .failed(let msg) = pairing {
                Section { Label(msg, systemImage: "exclamationmark.triangle").foregroundStyle(.orange) }
            }
        }
    }

    private var isFailed: Bool { if case .failed = pairing { return true }; return false }

    private var conflictSection: some View {
        Section("Conflicts") {
            ForEach(model.conflicts) { c in
                VStack(alignment: .leading, spacing: 6) {
                    Text("\(model.assets.first { $0.asset_id == c.asset_id }?.file_name ?? c.asset_id) · \(c.displayField)")
                        .font(.subheadline.weight(.semibold))
                    Text("Mac \(c.formatValue(c.mac_value)) (rev \(c.mac_revision)) · iPhone \(c.formatValue(c.device_value))").font(.footnote.monospacedDigit())
                    HStack {
                        Button("Keep Mac") { model.resolve(c, keepDevice: false) }
                        Button("Keep iPhone") { model.resolve(c, keepDevice: true) }
                    }
                    .buttonStyle(.bordered).controlSize(.small)
                }
            }
        }
    }

    // MARK: pairing & reconnect flow

    private func reconnect(mac: DiscoveredMac) async {
        reconnectError = nil
        do {
            let addr = try await Discovery.resolve(mac.endpoint)
            model.syncNow(address: addr)
        } catch {
            reconnectError = error.localizedDescription
        }
    }

    private func pair(mac: DiscoveredMac) async {
        pairing = .connecting(mac.name)
        do {
            let addr = try await Discovery.resolve(mac.endpoint)
            await pair(address: addr, label: mac.name)
        } catch {
            pairing = .failed(error.localizedDescription)
        }
    }

    private func pair(address: String, label: String) async {
        guard let core = model.core else { return }
        pairing = .connecting(label)
        do {
            let session = try await Task.detached { try core.beginPairing(address: address) }.value
            pairing = .showCode(session.code, label)
            _ = try await Task.detached { try core.waitPairing(session) }.value
            pairing = .idle
            model.paired()
        } catch {
            pairing = .failed(error.localizedDescription)
        }
    }

    /// DEBUG-only automation hook (see ios/README.md): `-LatentPairAddress host:port`.
    private func autoPairIfRequested() async {
        #if DEBUG
        if model.status?.server == nil, let addr = UserDefaults.standard.string(forKey: "LatentPairAddress") {
            await pair(address: addr, label: addr)
        }
        #endif
    }
}
