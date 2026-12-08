package de.tbuck.satchel.background

import android.app.NotificationManager
import android.content.Context
import android.content.Intent
import android.os.Bundle
import androidx.core.app.RemoteInput
import androidx.work.ListenableWorker.Result
import org.json.JSONObject
import org.junit.Assert.*
import org.junit.Test
import org.junit.runner.RunWith
import org.robolectric.RobolectricTestRunner
import org.robolectric.RuntimeEnvironment
import org.robolectric.Shadows.shadowOf
import org.robolectric.annotation.Config

@RunWith(RobolectricTestRunner::class)
@Config(sdk = [31])
class NotificationReplyTest {
  private val context: Context = RuntimeEnvironment.getApplication()
  private val manager = context.getSystemService(NotificationManager::class.java)

  private fun post(reply: String, target: String?) {
    shadowOf(RuntimeEnvironment.getApplication())
      .grantPermissions(android.Manifest.permission.POST_NOTIFICATIONS)
    assertNull(SatchelNotifications.showMail(
      context, "message", "thread", "account", "Work", "Ann", "Lunch", "Hi", false, reply, target,
    ))
  }

  private fun banner() = manager.activeNotifications.single { it.tag == "message" }.notification

  private fun replyActions() = banner().actions.filter { it.title == "Reply" }

  @Test fun onlyADirectReplyHasATextField() {
    post("direct", "ann@x.test")
    assertEquals(SatchelNotifications.KEY_REPLY_TEXT, replyActions().single().remoteInputs.single().resultKey)
    manager.cancelAll()
    post("composer", null)
    assertNull(replyActions().single().remoteInputs)
    manager.cancelAll()
    post("direct", null)
    assertNull(replyActions().single().remoteInputs)
    manager.cancelAll()
    post("none", null)
    assertTrue(replyActions().isEmpty())
  }

  @Test fun theTypedTextIsKeptBeforeAnythingElseRuns() {
    post("direct", "ann@x.test")
    val action = replyActions().single()
    val intent = shadowOf(action.actionIntent).savedIntent
    RemoteInput.addResultsToIntent(
      arrayOf(RemoteInput.Builder(SatchelNotifications.KEY_REPLY_TEXT).build()),
      intent,
      Bundle().apply { putCharSequence(SatchelNotifications.KEY_REPLY_TEXT, "  on my way \n") },
    )
    val scheduled = mutableListOf<String>()
    NotificationReplyIntake.accept(context, Intent(intent)) { _, id -> scheduled.add(id) }

    val pending = PendingReplies.load(context, scheduled.single())!!
    assertEquals("on my way", pending.text)
    assertEquals(listOf("message", "thread", "account", "ann@x.test"),
      listOf(pending.messageId, pending.threadId, pending.accountId, pending.target))
    // The banner shows the text and offers no second submit.
    assertNull(banner().actions)
    assertEquals(listOf("message"), SatchelNotifications.activeMailEventIds(context))
  }

  private fun pending(): PendingReply {
    val reply = PendingReply("r-1", "message", "thread", "account", "ann@x.test", "typed")
    assertTrue(PendingReplies.save(context, reply))
    return reply
  }

  private fun run(status: String?, attempt: Int = 0): Result =
    runNotificationReply(context, "r-1", attempt) { _, _, request ->
      assertEquals("typed", JSONObject(request).getString("text"))
      assertEquals("Reply", JSONObject(request).getString("emptySubject"))
      status?.let { """{"status":"$it"}""" }
    }

  private fun titles() = manager.activeNotifications
    .mapNotNull { it.notification.extras.getCharSequence("android.title")?.toString() }

  @Test fun aSentReplyClearsTheBannerAndTheFile() {
    post("direct", "ann@x.test")
    pending()
    assertEquals(Result.success(), run("sent"))
    assertTrue(PendingReplies.ids(context).isEmpty())
    assertTrue(manager.activeNotifications.isEmpty())
  }

  @Test fun aDraftOrAnOutboxItemIsSaidOnScreen() {
    pending()
    run("draft")
    assertEquals(listOf("Reply saved as draft"), titles())
    assertTrue(PendingReplies.ids(context).isEmpty())
    manager.cancelAll()
    pending()
    assertEquals(Result.retry(), run("pending"))
    assertEquals(listOf("r-1"), PendingReplies.ids(context))
    assertEquals(Result.success(), run("pending", 5))
    assertEquals(listOf("Reply not sent"), titles())
    assertTrue(PendingReplies.ids(context).isEmpty())
  }

  @Test fun anUnstoredReplyKeepsItsTextForTheNextStart() {
    pending()
    assertEquals(Result.retry(), run("not_stored"))
    assertEquals(Result.retry(), run(null))
    assertEquals(Result.success(), run(null, 5))
    assertEquals(listOf("r-1"), PendingReplies.ids(context))
    val shown = manager.activeNotifications.single().notification
    assertTrue(shown.extras.getCharSequence("android.text").toString().contains("typed"))
  }
}
