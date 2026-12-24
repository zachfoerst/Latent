// A library handle for background work.
//
// A Core must not be used from two threads at once, and the window's own handle belongs to
// the UI thread. Opening a new handle for every job is safe but discards everything the
// core keeps in memory, including the decoded photo that makes a slider drag fast. This
// class keeps one handle open and lets one job at a time use it.

#pragma once

#include <QByteArray>
#include <QMutex>
#include <QMutexLocker>
#include <QString>

#include "LatentCore.h"

namespace latent {

/// Which library to open, and the display its renders are aimed at.
struct CoreTarget {
    QString catalogPath;
    QString assetPath;
    QByteArray displayIcc;
};

class BackgroundCore {
public:
    /// Run `job(Core &)` with the handle, opening it first if needed. Returns false and
    /// sets `error` when it cannot be opened or close() was called.
    template <typename Job>
    bool run(const CoreTarget &target, QString *error, Job &&job) {
        QMutexLocker lock(&m_mutex);
        if (m_closed) {
            *error = QStringLiteral("the library was closed");
            return false;
        }
        if (!m_core.isValid()) {
            if (!Core::open(target.catalogPath, target.assetPath, target.displayIcc, &m_core,
                            error)) {
                return false;
            }
        } else if (m_icc != target.displayIcc && !m_core.setDisplayIcc(target.displayIcc, error)) {
            return false;
        }
        m_icc = target.displayIcc;
        job(m_core);
        return true;
    }

    /// Wait for the running job, close the handle and refuse later jobs. Needed before the
    /// catalog files are replaced on disk.
    void close() {
        QMutexLocker lock(&m_mutex);
        m_closed = true;
        m_core.close();
    }

private:
    QMutex m_mutex;
    Core m_core;
    QByteArray m_icc;
    bool m_closed = false;
};

}  // namespace latent
