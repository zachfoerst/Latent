#pragma once

#include <QStringList>
#include <QWidget>

namespace latent {

class Core;

/// Modal Sync dialog: pairing approval, devices, conflicts, share/unshare (P3-5).
void showSyncDialog(Core &core, const QStringList &selectedPhotoIds, QWidget *parent);

}  // namespace latent
