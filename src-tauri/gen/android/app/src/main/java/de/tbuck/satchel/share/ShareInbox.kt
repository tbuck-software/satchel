package de.tbuck.satchel.share

import android.content.Context
import android.content.Intent
import android.net.Uri
import android.provider.OpenableColumns
import org.json.JSONArray
import org.json.JSONObject
import java.io.File
import java.io.IOException
import java.util.UUID
import java.util.concurrent.Executors

/** One staged share, ready to hand to Rust. Files live under `cacheDir/share-inbox`. */
class StagedShare(
  val subject: String?,
  val text: String?,
  val to: List<String>,
  val cc: List<String>,
  val bcc: List<String>,
  val files: List<StagedFile>,
  val rejected: List<RejectedFile>,
) {
  fun toJson(): JSONObject = JSONObject().apply {
    put("pending", true)
    put("subject", subject ?: JSONObject.NULL)
    put("text", text ?: JSONObject.NULL)
    put("to", JSONArray(to))
    put("cc", JSONArray(cc))
    put("bcc", JSONArray(bcc))
    put("files", JSONArray(files.map {
      JSONObject().put("path", it.path).put("name", it.name).put("mimeType", it.mimeType).put("size", it.size)
    }))
    put("rejected", JSONArray(rejected.map {
      JSONObject().put("name", it.name).put("reason", it.reason).put("usedBytes", it.usedBytes)
    }))
  }
}

class StagedFile(val path: String, val name: String, val mimeType: String, val size: Long)

/** `reason` is `tooLarge`, `totalExceeded` or `readFailed`; the frontend maps it to a message. */
class RejectedFile(val name: String, val reason: String, val usedBytes: Long = 0)

/**
 * Copies shared streams into app-private storage and queues the result.
 *
 * Another app's `content://` grant lasts only while this task is alive, so the
 * copy starts the moment the intent arrives. Rust reads the copies; the webview
 * never sees a path (and its fs scope does not cover this folder).
 */
object ShareInbox {
  const val DIRECTORY = "share-inbox"
  private const val MAX_QUEUED = 5
  private const val STALE_AFTER_MS = 24L * 60 * 60 * 1000

  private val executor = Executors.newSingleThreadExecutor { Thread(it, "satchel-share-stage").apply { isDaemon = true } }
  private val queue = ArrayDeque<StagedShare>()
  private var listener: (() -> Unit)? = null

  /** Parse on the caller's thread (the intent is only valid there), copy on a worker. */
  fun capture(context: Context, intent: Intent?) {
    val app = context.applicationContext
    val parsed = ShareIntent.parse(intent, "${app.packageName}.fileprovider") ?: return
    executor.execute {
      val staged = runCatching { stage(app, parsed) }.getOrNull() ?: return@execute
      synchronized(this) {
        while (queue.size >= MAX_QUEUED) deleteStaged(queue.removeFirst())
        queue.addLast(staged)
      }
      synchronized(this) { listener }?.invoke()
    }
  }

  @Synchronized
  fun take(): StagedShare? = queue.removeFirstOrNull()

  fun setListener(value: (() -> Unit)?) {
    val notify = synchronized(this) {
      listener = value
      value != null && queue.isNotEmpty()
    }
    if (notify) value?.invoke()
  }

  fun stage(context: Context, parsed: ParsedShare): StagedShare {
    val root = File(context.cacheDir, DIRECTORY)
    sweepStale(root)
    val directory = File(root, UUID.randomUUID().toString())
    val files = ArrayList<StagedFile>()
    val rejected = ArrayList<RejectedFile>()
    parsed.refused.forEach { rejected.add(RejectedFile(it, "readFailed")) }
    var used = 0L
    if (parsed.uris.isNotEmpty() && !directory.mkdirs() && !directory.isDirectory) {
      parsed.uris.forEach { rejected.add(RejectedFile(ShareIntent.fileName(null, it), "readFailed")) }
      return StagedShare(parsed.subject, parsed.text, parsed.to, parsed.cc, parsed.bcc, emptyList(), rejected)
    }
    val singleStream = parsed.uris.size == 1
    parsed.uris.forEachIndexed { index, uri ->
      val resolver = context.contentResolver
      val (displayName, declaredSize) = query(context, uri)
      val mime = ShareIntent.mimeType(
        runCatching { resolver.getType(uri) }.getOrNull(),
        if (singleStream) parsed.intentType else null,
        displayName ?: "",
      )
      val name = ShareIntent.fileName(displayName, uri, mime)
      if (declaredSize > ShareLimits.MAX_FILE_BYTES) {
        rejected.add(RejectedFile(name, "tooLarge"))
        return@forEachIndexed
      }
      val target = File(directory, index.toString())
      val budget = minOf(ShareLimits.MAX_FILE_BYTES, ShareLimits.MAX_TOTAL_BYTES - used)
      try {
        val size = copyBounded(context, uri, target, budget)
        if (size < 0) {
          target.delete()
          rejected.add(
            if (budget < ShareLimits.MAX_FILE_BYTES) RejectedFile(name, "totalExceeded", used)
            else RejectedFile(name, "tooLarge"),
          )
        } else {
          used += size
          files.add(StagedFile(target.absolutePath, name, mime, size))
        }
      } catch (_: IOException) {
        target.delete()
        rejected.add(RejectedFile(name, "readFailed"))
      } catch (_: SecurityException) {
        target.delete()
        rejected.add(RejectedFile(name, "readFailed"))
      }
    }
    if (files.isEmpty()) directory.deleteRecursively()
    return StagedShare(parsed.subject, parsed.text, parsed.to, parsed.cc, parsed.bcc, files, rejected)
  }

  /** Bytes copied, or -1 when the stream is longer than [limit]. The declared size is not trusted. */
  private fun copyBounded(context: Context, uri: Uri, target: File, limit: Long): Long {
    val input = context.contentResolver.openInputStream(uri) ?: throw IOException("no stream")
    input.use { source ->
      target.outputStream().use { sink ->
        val buffer = ByteArray(64 * 1024)
        var total = 0L
        while (true) {
          val read = source.read(buffer)
          if (read < 0) return total
          total += read
          if (total > limit) return -1
          sink.write(buffer, 0, read)
        }
      }
    }
  }

  private fun query(context: Context, uri: Uri): Pair<String?, Long> = runCatching {
    context.contentResolver.query(uri, arrayOf(OpenableColumns.DISPLAY_NAME, OpenableColumns.SIZE), null, null, null)?.use { cursor ->
      if (!cursor.moveToFirst()) return@use null to -1L
      val nameIndex = cursor.getColumnIndex(OpenableColumns.DISPLAY_NAME)
      val sizeIndex = cursor.getColumnIndex(OpenableColumns.SIZE)
      val name = if (nameIndex >= 0 && !cursor.isNull(nameIndex)) cursor.getString(nameIndex) else null
      val size = if (sizeIndex >= 0 && !cursor.isNull(sizeIndex)) cursor.getLong(sizeIndex) else -1L
      name to size
    }
  }.getOrNull() ?: (null to -1L)

  private fun deleteStaged(share: StagedShare) {
    share.files.firstOrNull()?.let { File(it.path).parentFile?.deleteRecursively() }
  }

  private fun sweepStale(root: File) {
    val cutoff = System.currentTimeMillis() - STALE_AFTER_MS
    root.listFiles()?.forEach { if (it.lastModified() < cutoff) it.deleteRecursively() }
  }
}
