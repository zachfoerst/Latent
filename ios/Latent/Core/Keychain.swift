import Foundation
import Security

/// Stores the device's sync identity (X25519 key pair) in the Keychain, readable only on
/// this device after first unlock, never synced to iCloud.
enum Keychain {
    private static let service = "app.latent.mobile.sync-identity"
    private static let account = "device"

    static func loadOrCreateIdentity() throws -> String {
        if let existing = try load() { return existing }
        let fresh = Core.generateIdentity()
        try save(fresh)
        return fresh
    }

    private static func load() throws -> String? {
        let q: [String: Any] = [
            kSecClass as String: kSecClassGenericPassword,
            kSecAttrService as String: service,
            kSecAttrAccount as String: account,
            kSecReturnData as String: true,
            kSecMatchLimit as String: kSecMatchLimitOne,
        ]
        var out: AnyObject?
        let status = SecItemCopyMatching(q as CFDictionary, &out)
        switch status {
        case errSecSuccess:
            guard let d = out as? Data, let identity = String(data: d, encoding: .utf8) else {
                throw CoreError(kind: "keychain", message: "the stored sync identity is not valid UTF-8")
            }
            return identity
        case errSecItemNotFound:
            // Only "not found" means this device has never been paired. Any other error
            // (e.g. the device is locked) must not silently create a new identity.
            return nil
        default:
            throw CoreError(kind: "keychain", message: "cannot read the sync identity (OSStatus \(status))")
        }
    }

    private static func save(_ value: String) throws {
        let base: [String: Any] = [
            kSecClass as String: kSecClassGenericPassword,
            kSecAttrService as String: service,
            kSecAttrAccount as String: account,
        ]
        let deleteStatus = SecItemDelete(base as CFDictionary)
        if deleteStatus != errSecSuccess && deleteStatus != errSecItemNotFound {
            throw CoreError(kind: "keychain", message: "cannot replace the sync identity (OSStatus \(deleteStatus))")
        }
        var add = base
        add[kSecValueData as String] = Data(value.utf8)
        add[kSecAttrAccessible as String] = kSecAttrAccessibleAfterFirstUnlockThisDeviceOnly
        let addStatus = SecItemAdd(add as CFDictionary, nil)
        if addStatus != errSecSuccess {
            throw CoreError(kind: "keychain", message: "cannot save the sync identity (OSStatus \(addStatus))")
        }
    }
}
