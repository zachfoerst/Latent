package app.latent.latent_mobile

import android.app.Activity
import android.content.ContentValues
import android.content.Context
import android.content.Intent
import android.graphics.Bitmap
import android.graphics.BitmapFactory
import android.graphics.ColorSpace
import android.net.Uri
import android.net.nsd.NsdManager
import android.net.nsd.NsdServiceInfo
import android.os.Build
import android.provider.MediaStore
import android.provider.OpenableColumns
import io.flutter.embedding.android.FlutterActivity
import io.flutter.embedding.engine.FlutterEngine
import io.flutter.plugin.common.MethodChannel
import java.io.File
import java.io.FileOutputStream
import java.nio.ByteBuffer
import java.util.UUID
import kotlin.math.max
import kotlin.math.roundToInt

class MainActivity : FlutterActivity() {
    private val channelName = "latent/platform"
    private val pickRequestCode = 47812
    private var channel: MethodChannel? = null
    private var nsdManager: NsdManager? = null
    private var discoveryListener: NsdManager.DiscoveryListener? = null
    private val discoveredServices = mutableMapOf<String, NsdServiceInfo>()
    private var pendingPickResult: MethodChannel.Result? = null

    override fun configureFlutterEngine(flutterEngine: FlutterEngine) {
        super.configureFlutterEngine(flutterEngine)
        val ch = MethodChannel(flutterEngine.dartExecutor.binaryMessenger, channelName)
        channel = ch
        ch.setMethodCallHandler { call, result ->
            when (call.method) {
                "deviceInfo" -> {
                    val dataDir = File(filesDir, "Latent").apply { mkdirs() }
                    val cacheDir = File(cacheDir, "LatentThumbs").apply { mkdirs() }
                    val supportsP3 = Build.VERSION.SDK_INT >= Build.VERSION_CODES.O &&
                        resources.configuration.isScreenWideColorGamut
                    result.success(
                        mapOf(
                            "deviceName" to Build.MODEL,
                            "dataDir" to dataDir.absolutePath,
                            "cacheDir" to cacheDir.absolutePath,
                            "supportsP3" to supportsP3,
                            "launchArgs" to emptyList<String>()
                        )
                    )
                }
                "loadIdentity" -> {
                    val prefs = getSharedPreferences("latent_identity", Context.MODE_PRIVATE)
                    result.success(prefs.getString("device_hex", null))
                }
                "saveIdentity" -> {
                    val hex = call.argument<String>("hex")
                    if (hex == null) {
                        result.error("bad_args", "missing hex", null)
                    } else {
                        getSharedPreferences("latent_identity", Context.MODE_PRIVATE)
                            .edit().putString("device_hex", hex).apply()
                        result.success(null)
                    }
                }
                "bonjourStart" -> {
                    startNsd()
                    result.success(null)
                }
                "bonjourStop" -> {
                    stopNsd()
                    result.success(null)
                }
                "bonjourResolve" -> {
                    val name = call.argument<String>("name")
                    val info = name?.let { discoveredServices[it] }
                    if (info == null || nsdManager == null) {
                        result.error("not_found", "Mac not discovered", null)
                    } else {
                        @Suppress("DEPRECATION")
                        nsdManager?.resolveService(info, object : NsdManager.ResolveListener {
                            override fun onResolveFailed(serviceInfo: NsdServiceInfo, errorCode: Int) {
                                runOnUiThread { result.error("network", "NSD resolve failed ($errorCode)", null) }
                            }
                            override fun onServiceResolved(serviceInfo: NsdServiceInfo) {
                                @Suppress("DEPRECATION")
                                val host = serviceInfo.host?.hostAddress
                                val port = serviceInfo.port
                                runOnUiThread {
                                    if (host != null) result.success("$host:$port")
                                    else result.error("network", "no host address", null)
                                }
                            }
                        })
                    }
                }
                "encodeJpeg" -> {
                    val rgba = call.argument<ByteArray>("rgba")
                    val width = call.argument<Int>("width") ?: 0
                    val height = call.argument<Int>("height") ?: 0
                    val colorSpace = call.argument<Int>("colorSpace") ?: 0
                    val quality = ((call.argument<Double>("quality") ?: 0.92) * 100.0).toInt().coerceIn(1, 100)
                    val fileName = call.argument<String>("fileName") ?: "latent_export.jpg"
                    if (rgba == null || width <= 0 || height <= 0) {
                        result.error("bad_args", "invalid image arguments", null)
                    } else {
                        try {
                            val bmp = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.O) {
                                val cs = if (colorSpace == 1) ColorSpace.get(ColorSpace.Named.DISPLAY_P3)
                                    else ColorSpace.get(ColorSpace.Named.SRGB)
                                Bitmap.createBitmap(width, height, Bitmap.Config.ARGB_8888, true, cs)
                            } else {
                                Bitmap.createBitmap(width, height, Bitmap.Config.ARGB_8888)
                            }
                            bmp.copyPixelsFromBuffer(ByteBuffer.wrap(rgba))
                            val outFile = File(cacheDir, fileName)
                            FileOutputStream(outFile).use { fos ->
                                bmp.compress(Bitmap.CompressFormat.JPEG, quality, fos)
                            }
                            bmp.recycle()
                            result.success(mapOf("path" to outFile.absolutePath, "byteCount" to outFile.length().toInt()))
                        } catch (e: Exception) {
                            result.error("export", e.message, null)
                        }
                    }
                }
                "saveToPhotos" -> {
                    val path = call.argument<String>("path")
                    if (path == null) {
                        result.error("bad_args", "missing path", null)
                    } else {
                        try {
                            val file = File(path)
                            val values = ContentValues().apply {
                                put(MediaStore.Images.Media.DISPLAY_NAME, file.name)
                                put(MediaStore.Images.Media.MIME_TYPE, "image/jpeg")
                            }
                            val uri = contentResolver.insert(MediaStore.Images.Media.EXTERNAL_CONTENT_URI, values)
                            if (uri != null) {
                                contentResolver.openOutputStream(uri)?.use { out ->
                                    file.inputStream().use { it.copyTo(out) }
                                }
                                result.success(null)
                            } else {
                                result.error("photos", "could not insert MediaStore entry", null)
                            }
                        } catch (e: Exception) {
                            result.error("photos", e.message, null)
                        }
                    }
                }
                "shareFile" -> {
                    val path = call.argument<String>("path")
                    if (path == null) {
                        result.error("bad_args", "missing path", null)
                    } else {
                        val intent = Intent(Intent.ACTION_SEND).apply {
                            type = "image/jpeg"
                            putExtra(Intent.EXTRA_SUBJECT, File(path).name)
                        }
                        startActivity(Intent.createChooser(intent, "Share JPEG"))
                        result.success(null)
                    }
                }
                "pickLocalPhotos" -> {
                    if (pendingPickResult != null) {
                        result.error("busy", "photo picker already open", null)
                    } else {
                        pendingPickResult = result
                        val intent = Intent(Intent.ACTION_OPEN_DOCUMENT).apply {
                            addCategory(Intent.CATEGORY_OPENABLE)
                            type = "image/*"
                            putExtra(Intent.EXTRA_ALLOW_MULTIPLE, true)
                        }
                        @Suppress("DEPRECATION")
                        startActivityForResult(intent, pickRequestCode)
                    }
                }
                else -> result.notImplemented()
            }
        }
    }

    @Deprecated("Overrides FlutterActivity")
    override fun onActivityResult(requestCode: Int, resultCode: Int, data: Intent?) {
        super.onActivityResult(requestCode, resultCode, data)
        if (requestCode != pickRequestCode) return
        val callback = pendingPickResult ?: return
        pendingPickResult = null
        if (resultCode != Activity.RESULT_OK || data == null) {
            callback.success(emptyList<Map<String, Any>>())
            return
        }
        val uris = mutableListOf<Uri>()
        data.clipData?.let { clip ->
            for (i in 0 until clip.itemCount) uris.add(clip.getItemAt(i).uri)
        } ?: data.data?.let { uris.add(it) }

        val items = mutableListOf<Map<String, Any>>()
        for (uri in uris) {
            decodeAndroidUri(uri)?.let { items.add(it) }
        }
        callback.success(items)
    }

    private fun decodeAndroidUri(uri: Uri): Map<String, Any>? {
        val name = queryDisplayName(uri) ?: "IMG_${System.currentTimeMillis()}.jpg"
        val rawBmp = contentResolver.openInputStream(uri)?.use { BitmapFactory.decodeStream(it) } ?: return null
        val srcW = rawBmp.width
        val srcH = rawBmp.height
        val scale = (2048.0 / max(srcW, srcH).toDouble()).coerceAtMost(1.0)
        val w = max(1, (srcW * scale).roundToInt())
        val h = max(1, (srcH * scale).roundToInt())
        val scaled = if (scale < 1.0) Bitmap.createScaledBitmap(rawBmp, w, h, true) else rawBmp
        val bmp = if (scaled.config == Bitmap.Config.ARGB_8888) scaled else scaled.copy(Bitmap.Config.ARGB_8888, false)
        val buf = ByteBuffer.allocate(w * h * 4)
        bmp.copyPixelsToBuffer(buf)
        if (bmp !== rawBmp) bmp.recycle()
        if (scaled !== rawBmp && scaled !== bmp) scaled.recycle()
        rawBmp.recycle()

        val outFile = File(cacheDir, "latent_rgba_${UUID.randomUUID()}.rgba")
        outFile.writeBytes(buf.array())
        return mapOf(
            "fileName" to name,
            "rgbaPath" to outFile.absolutePath,
            "width" to w,
            "height" to h,
            "colorSpace" to 0,
            "meta" to mapOf(
                "source_width" to srcW,
                "source_height" to srcH,
                "camera" to Build.MODEL,
                "capture_time_unix" to (System.currentTimeMillis() / 1000L)
            )
        )
    }

    private fun queryDisplayName(uri: Uri): String? {
        contentResolver.query(uri, arrayOf(OpenableColumns.DISPLAY_NAME), null, null, null)?.use { c ->
            if (c.moveToFirst()) return c.getString(0)
        }
        return null
    }

    private fun startNsd() {
        if (discoveryListener != null) return
        val mgr = getSystemService(Context.NSD_SERVICE) as NsdManager
        nsdManager = mgr
        val listener = object : NsdManager.DiscoveryListener {
            override fun onDiscoveryStarted(regType: String) {}
            override fun onServiceFound(service: NsdServiceInfo) {
                discoveredServices[service.serviceName] = service
                val names = discoveredServices.keys.sorted()
                runOnUiThread { channel?.invokeMethod("onDiscoveredMacs", names) }
            }
            override fun onServiceLost(service: NsdServiceInfo) {
                discoveredServices.remove(service.serviceName)
                val names = discoveredServices.keys.sorted()
                runOnUiThread { channel?.invokeMethod("onDiscoveredMacs", names) }
            }
            override fun onDiscoveryStopped(serviceType: String) {}
            override fun onStartDiscoveryFailed(serviceType: String, errorCode: Int) {}
            override fun onStopDiscoveryFailed(serviceType: String, errorCode: Int) {}
        }
        discoveryListener = listener
        mgr.discoverServices("_latent-sync._tcp.", NsdManager.PROTOCOL_DNS_SD, listener)
    }

    private fun stopNsd() {
        discoveryListener?.let { nsdManager?.stopServiceDiscovery(it) }
        discoveryListener = null
        discoveredServices.clear()
    }
}
