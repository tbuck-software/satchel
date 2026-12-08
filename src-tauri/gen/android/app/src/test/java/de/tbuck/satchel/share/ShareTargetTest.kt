package de.tbuck.satchel.share

import android.content.ClipData
import android.content.ContentProvider
import android.content.ContentValues
import android.content.Context
import android.content.Intent
import android.database.MatrixCursor
import android.net.Uri
import android.provider.OpenableColumns
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test
import org.junit.runner.RunWith
import org.robolectric.Robolectric
import org.robolectric.RobolectricTestRunner
import org.robolectric.RuntimeEnvironment
import org.robolectric.Shadows.shadowOf
import org.robolectric.annotation.Config
import java.io.ByteArrayInputStream
import java.io.File
import java.io.InputStream

@RunWith(RobolectricTestRunner::class)
@Config(sdk = [34])
class ShareTargetTest {
  private val context: Context = RuntimeEnvironment.getApplication()
  private val own = "${context.packageName}.fileprovider"

  private fun send(configure: Intent.() -> Unit) = Intent(Intent.ACTION_SEND).apply(configure)

  private fun register(uri: Uri, stream: InputStream) {
    shadowOf(context.contentResolver).registerInputStream(uri, stream)
  }

  private fun bytes(count: Int) = ByteArrayInputStream(ByteArray(count) { 1 })

  @Test fun sharedLinkWithSubjectBecomesTextAndSubject() {
    val parsed = ShareIntent.parse(
      send {
        type = "text/plain"
        putExtra(Intent.EXTRA_TEXT, "https://example.org/a")
        putExtra(Intent.EXTRA_SUBJECT, " Page\ntitle ")
      },
      own,
    )!!
    assertEquals("https://example.org/a", parsed.text)
    assertEquals("Page title", parsed.subject)
    assertTrue(parsed.uris.isEmpty())
  }

  @Test fun intentsThatShareNothingAreIgnored() {
    assertNull(ShareIntent.parse(send { type = "text/plain" }, own))
    assertNull(ShareIntent.parse(Intent(Intent.ACTION_VIEW), own))
    assertNull(ShareIntent.parse(null, own))
  }

  @Test fun fileUrisAndOwnProviderAreRefusedNotOpened() {
    val parsed = ShareIntent.parse(
      Intent(Intent.ACTION_SEND_MULTIPLE).apply {
        type = "*/*"
        putParcelableArrayListExtra(
          Intent.EXTRA_STREAM,
          arrayListOf(
            Uri.parse("file:///data/data/de.tbuck.satchel/databases/satchel.db"),
            Uri.parse("content://$own/satchel_cache/secret"),
            Uri.parse("content://media/external/images/1"),
          ),
        )
      },
      own,
    )!!
    assertEquals(listOf("content://media/external/images/1"), parsed.uris.map { it.toString() })
    assertEquals(2, parsed.refused.size)
  }

  @Test fun clipDataIsTheFallbackForStreams() {
    val uri = Uri.parse("content://media/external/images/7")
    val parsed = ShareIntent.parse(send { clipData = ClipData.newRawUri("x", uri) }, own)!!
    assertEquals(listOf(uri), parsed.uris)
  }

  @Test fun recipientsComeFromTheShareExtras() {
    val parsed = ShareIntent.parse(
      send {
        putExtra(Intent.EXTRA_TEXT, "hi")
        putExtra(Intent.EXTRA_EMAIL, arrayOf("a@example.org", "not an address", " b@example.org "))
      },
      own,
    )!!
    assertEquals(listOf("a@example.org", "b@example.org"), parsed.to)
  }

  @Test fun clearingStopsAShareFromBeingStagedTwice() {
    val intent = send { putExtra(Intent.EXTRA_TEXT, "x") }
    ShareIntent.clear(intent)
    assertFalse(ShareIntent.isShare(intent))
    assertNull(ShareIntent.parse(intent, own))
  }

  @Test fun fileNamesCannotCarryAPath() {
    val uri = Uri.parse("content://p/1")
    assertEquals("passwd", ShareIntent.fileName("../../etc/passwd", uri))
    assertEquals("hidden", ShareIntent.fileName("..hidden", uri))
    assertEquals("attachment", ShareIntent.fileName("  ", Uri.parse("content://p/")))
    assertEquals("photo.jpg", ShareIntent.fileName("photo", uri, "image/jpeg"))
    assertTrue(ShareIntent.fileName("a".repeat(500) + ".pdf", uri).length <= ShareLimits.MAX_NAME_CHARS)
    assertTrue(ShareIntent.fileName("a".repeat(500) + ".pdf", uri).endsWith(".pdf"))
  }

  @Test fun mimeTypePrefersTheProviderAndNeverKeepsAWildcard() {
    assertEquals("image/png", ShareIntent.mimeType("image/png", "image/*", "x.jpg"))
    assertEquals("image/jpeg", ShareIntent.mimeType(null, "image/jpeg", "x.png"))
    assertEquals("application/pdf", ShareIntent.mimeType(null, "*/*", "x.pdf"))
    assertEquals("application/octet-stream", ShareIntent.mimeType(null, "*/*", "x.unknownext"))
    assertEquals("application/octet-stream", ShareIntent.mimeType("bad type", null, "noext"))
  }

  @Test fun stagesFilesWithinTheComposerLimits() {
    val a = Uri.parse("content://share.test/a")
    val b = Uri.parse("content://share.test/b")
    val c = Uri.parse("content://share.test/c")
    val d = Uri.parse("content://share.test/d")
    register(a, bytes(10_000_000))
    register(b, bytes(9_000_000))
    register(c, bytes(2_000_000)) // 21 MB in total: over the composer's budget
    register(d, bytes(25_000_001)) // longer than what is left of the budget
    val staged = ShareInbox.stage(
      context,
      ParsedShare(null, null, emptyList(), emptyList(), emptyList(), listOf(a, b, c, d), emptyList(), "*/*"),
    )
    assertEquals(2, staged.files.size)
    assertEquals(19_000_000L, staged.files.sumOf { it.size })
    assertEquals(listOf("totalExceeded", "totalExceeded"), staged.rejected.map { it.reason })
    assertEquals(19_000_000L, staged.rejected.first().usedBytes)
    staged.files.forEach {
      assertTrue(File(it.path).canonicalPath.startsWith(File(context.cacheDir, ShareInbox.DIRECTORY).canonicalPath))
      assertEquals(it.size, File(it.path).length())
    }
    // Rejected copies leave nothing behind.
    assertEquals(2, File(staged.files.first().path).parentFile!!.listFiles()!!.size)
  }

  /** Declares a size without a stream, like a provider that knows a file is huge. */
  class SizedProvider : ContentProvider() {
    override fun onCreate() = true
    override fun query(uri: Uri, p: Array<String>?, s: String?, a: Array<String>?, o: String?) =
      MatrixCursor(arrayOf(OpenableColumns.DISPLAY_NAME, OpenableColumns.SIZE)).apply {
        addRow(arrayOf("movie.mp4", 30_000_000L))
      }
    override fun getType(uri: Uri) = "video/mp4"
    override fun insert(uri: Uri, values: ContentValues?): Uri? = null
    override fun delete(uri: Uri, s: String?, a: Array<String>?) = 0
    override fun update(uri: Uri, v: ContentValues?, s: String?, a: Array<String>?) = 0
  }

  @Test fun aDeclaredSizeOverTheFileLimitIsRejectedWithoutReading() {
    Robolectric.buildContentProvider(SizedProvider::class.java).create("sized.test")
    val staged = ShareInbox.stage(
      context,
      ParsedShare(null, null, emptyList(), emptyList(), emptyList(), listOf(Uri.parse("content://sized.test/1")), emptyList(), null),
    )
    assertTrue(staged.files.isEmpty())
    assertEquals(listOf("tooLarge"), staged.rejected.map { it.reason })
    assertEquals("movie.mp4", staged.rejected.single().name)
  }

  @Test fun anUnreadableStreamIsReportedNotThrown() {
    val staged = ShareInbox.stage(
      context,
      ParsedShare("s", "t", emptyList(), emptyList(), emptyList(), listOf(Uri.parse("content://share.test/missing")), emptyList(), null),
    )
    assertTrue(staged.files.isEmpty())
    assertEquals(listOf("readFailed"), staged.rejected.map { it.reason })
    assertEquals("t", staged.text)
  }
}
