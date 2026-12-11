package de.tbuck.satchel.background

import android.Manifest
import android.app.ActivityManager
import android.app.Notification
import android.app.NotificationChannel
import android.app.NotificationManager
import android.content.Context
import android.graphics.Bitmap
import android.util.Base64
import android.os.Process
import androidx.core.app.NotificationCompat
import androidx.work.ListenableWorker.Result
import org.json.JSONArray
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNotNull
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Before
import org.junit.Test
import org.junit.runner.RunWith
import org.robolectric.RobolectricTestRunner
import org.robolectric.RuntimeEnvironment
import org.robolectric.Shadows.shadowOf
import org.robolectric.annotation.Config

@RunWith(RobolectricTestRunner::class)
@Config(sdk = [28, 36])
class BackgroundMailSyncTest {
  @Before fun allowMailNotifications() {
    shadowOf(RuntimeEnvironment.getApplication()).grantPermissions(Manifest.permission.POST_NOTIFICATIONS)
  }

  @Test fun serviceProcessWithoutAnActiveMailboxFetchStillDeliversMail() {
    val context: Context = RuntimeEnvironment.getApplication()
    val service = ActivityManager.RunningAppProcessInfo(context.packageName, Process.myPid() + 1, arrayOf(context.packageName))
    service.importance = ActivityManager.RunningAppProcessInfo.IMPORTANCE_SERVICE
    shadowOf(context.getSystemService(ActivityManager::class.java)).setProcesses(listOf(service))

    var receipt = JSONArray()
    val result = runBackgroundMailSync(context, 0, { _, _, _ ->
      """{"notifications":[{"eventId":"arrival","threadId":"thread","accountId":"account",
         "accountLabel":"Inbox","sender":"Sender","subject":"Login code","preview":"Test"}]}"""
    }, { _, _, entries ->
      receipt = JSONArray(entries)
      null
    })
    assertEquals(Result.success(), result)
    assertTrue(context.getSystemService(NotificationManager::class.java).activeNotifications.any { it.tag == "arrival" })
    assertEquals("arrival", receipt.getJSONObject(0).getString("eventId"))
    assertTrue(receipt.getJSONObject(0).getBoolean("shown"))
  }

  @Test fun eventDismissalUpdatesOnlyItsGroupAndKeepsSiblingAlerts() {
    val context: Context = RuntimeEnvironment.getApplication()
    val manager = context.getSystemService(NotificationManager::class.java)
    postMail(context, "old-a", "one")
    postMail(context, "remaining-a", "one")
    postMail(context, "b", "two")
    postMail(context, "c", "two")
    manager.notify("service-event", 0, NotificationCompat.Builder(context, SatchelNotifications.CHANNEL_ID)
      .setSmallIcon(android.R.drawable.ic_dialog_info)
      .setContentTitle("Not mail")
      .setGroup("${SatchelNotifications.GROUP_KEY}.one")
      .build())
    assertEquals(setOf("old-a", "remaining-a", "b", "c"), SatchelNotifications.activeMailEventIds(context).toSet())

    assertNotNull(summary(manager, "one"))
    assertNotNull(summary(manager, "two"))
    SatchelNotifications.dismissMailEvents(context, listOf("old-a", "service-event", "unknown"))
    assertEquals(setOf("remaining-a", "b", "c"), SatchelNotifications.activeMailEventIds(context).toSet())
    assertTrue(manager.activeNotifications.any { it.tag == "service-event" })
    val updated = summary(manager, "one")!!
    val lines = updated.extras.getCharSequenceArray(Notification.EXTRA_TEXT_LINES)!!.map { it.toString() }
    assertEquals(listOf("Sender · remaining-a"), lines)
    assertNotNull(summary(manager, "two"))

    SatchelNotifications.dismissMailEvents(context, listOf("remaining-a"))
    assertNull(summary(manager, "one"))
    assertNotNull(summary(manager, "two"))
    assertEquals(setOf("b", "c"), SatchelNotifications.activeMailEventIds(context).toSet())
  }

  @Test fun headlessSyncSendsActiveIdsAndDismissesBeforePosting() {
    val context: Context = RuntimeEnvironment.getApplication()
    val manager = context.getSystemService(NotificationManager::class.java)
    postMail(context, "stale", "a")
    postMail(context, "replaced", "a")
    postMail(context, "sibling", "a")
    var receipt = JSONArray()

    val result = runBackgroundMailSync(context, 0, { _, _, activeJson ->
      val active = JSONArray(activeJson)
      assertEquals(setOf("stale", "replaced", "sibling"), (0 until active.length()).map(active::getString).toSet())
      """{"dismissEventIds":["stale","replaced"],"notifications":[{"eventId":"replaced","threadId":"thread",
        "accountId":"a","accountLabel":"Inbox","sender":"Sender","subject":"Changed subject","preview":"Test"}]}"""
    }, { _, _, entries ->
      receipt = JSONArray(entries)
      null
    })

    assertEquals(Result.success(), result)
    assertEquals(setOf("replaced", "sibling"), SatchelNotifications.activeMailEventIds(context).toSet())
    assertFalse(manager.activeNotifications.any { it.tag == "stale" })
    val replaced = manager.activeNotifications.single { it.tag == "replaced" }
    assertEquals("Changed subject", replaced.notification.extras.getString(SatchelNotifications.EXTRA_SUBJECT))
    assertEquals("replaced", receipt.getJSONObject(0).getString("eventId"))
  }

  @Test fun mailOffersDeleteInsteadOfReplyAndShowsTheSenderPicture() {
    val context: Context = RuntimeEnvironment.getApplication()
    val manager = context.getSystemService(NotificationManager::class.java)
    val png = java.io.ByteArrayOutputStream().also {
      Bitmap.createBitmap(4, 2, Bitmap.Config.ARGB_8888).compress(Bitmap.CompressFormat.PNG, 100, it)
    }.toByteArray()
    val avatar = "data:image/png;base64," + Base64.encodeToString(png, Base64.NO_WRAP)
    assertNull(SatchelNotifications.showMail(
      context, "mail", "thread", "account", "Inbox", "Sender", "Subject", "Test", false,
      SatchelNotifications.REPLY_DIRECT, "sender@example.test", avatar = avatar,
    ))
    assertNull(SatchelNotifications.showMail(
      context, "chat", "chat-thread", "account", "Inbox", "Sender", "Subject", "Test", false,
      SatchelNotifications.REPLY_CHAT_COMPOSER,
    ))

    val mail = manager.activeNotifications.single { it.tag == "mail" }.notification
    assertEquals(listOf("Done", "Mark as read", "Delete"), mail.actions.map { it.title.toString() })
    assertNotNull(mail.getLargeIcon())
    val chat = manager.activeNotifications.single { it.tag == "chat" }.notification
    assertEquals("Reply", chat.actions.last().title.toString())
    assertNull(chat.getLargeIcon())
  }

  private fun summary(manager: NotificationManager, accountId: String): Notification? =
    manager.activeNotifications.singleOrNull {
      it.notification.group == "${SatchelNotifications.GROUP_KEY}.$accountId" &&
        (it.notification.flags and Notification.FLAG_GROUP_SUMMARY) != 0
    }?.notification

  private fun postMail(context: Context, eventId: String, accountId: String) {
    assertNull(SatchelNotifications.showMail(
      context, eventId, "shared-thread", accountId, "Inbox", "Sender", eventId, "Test", false,
    ))
  }

  @Test fun disabledMailChannelIsReportedAsSuppressed() {
    val context: Context = RuntimeEnvironment.getApplication()
    val manager = context.getSystemService(NotificationManager::class.java)
    manager.createNotificationChannel(NotificationChannel(
      SatchelNotifications.CHANNEL_ID, "Mail", NotificationManager.IMPORTANCE_NONE,
    ))
    assertEquals(SatchelNotifications.REASON_PERMISSION_DENIED, showMail(context))
  }

  @Test fun disabledAppNotificationsAreReportedAsSuppressed() {
    val context: Context = RuntimeEnvironment.getApplication()
    shadowOf(context.getSystemService(NotificationManager::class.java)).setNotificationsEnabled(false)
    assertEquals(SatchelNotifications.REASON_PERMISSION_DENIED, showMail(context))
  }

  private fun showMail(context: Context): String? = SatchelNotifications.showMail(
    context, "arrival", "thread", "account", "Inbox", "Sender", "Login code", "Test", true,
  )
}
