package dev.helm.jetbrains.rpc

import org.junit.Assert.assertEquals
import org.junit.Assert.assertNull
import org.junit.Rule
import org.junit.Test
import org.junit.rules.TemporaryFolder
import java.io.File

class DiscoveryTest {
    @get:Rule
    val tmp = TemporaryFolder()

    private fun discovery(helmHome: String?, userHome: String = tmp.root.path) =
        DaemonDiscovery(env = { name -> if (name == "HELM_HOME") helmHome else null }, userHome = { userHome })

    @Test
    fun missingFileIsNull() {
        assertNull(discovery(tmp.newFolder("empty").path).read())
    }

    @Test
    fun validFileHasFields() {
        val home = tmp.newFolder("home")
        File(home, "daemon.json").writeText("""{"port":4711,"token":"t0k","pid":42,"version":"0.0.1","future":1}""")
        val info = discovery(home.path).read()!!
        assertEquals(4711L, info.port)
        assertEquals("t0k", info.token)
        assertEquals(42L, info.pid)
        assertEquals("0.0.1", info.version)
    }

    @Test
    fun unparsableFileIsNull() {
        val home = tmp.newFolder("home")
        File(home, "daemon.json").writeText("""{"port":""")
        assertNull(discovery(home.path).read())
        File(home, "daemon.json").writeText("""{"port":1}""")
        assertNull("missing required fields", discovery(home.path).read())
    }

    @Test
    fun helmHomeIsHonoured() {
        val user = tmp.newFolder("user")
        val custom = tmp.newFolder("custom")
        assertEquals(custom.toPath(), discovery(custom.path, user.path).helmHome())
        assertEquals(user.toPath().resolve(".helm"), discovery(null, user.path).helmHome())
        assertEquals("empty HELM_HOME is unset", user.toPath().resolve(".helm"), discovery("", user.path).helmHome())

        File(custom, "daemon.json").writeText("""{"port":1,"token":"a","pid":1,"version":"v"}""")
        assertEquals(1L, discovery(custom.path, user.path).read()?.port)
        assertNull("reads \$HELM_HOME, not ~/.helm", discovery(null, user.path).read())
    }
}
