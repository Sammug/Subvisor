package dev.subvisor.jetbrains.rpc

import org.junit.Assert.assertEquals
import org.junit.Assert.assertNull
import org.junit.Rule
import org.junit.Test
import org.junit.rules.TemporaryFolder
import java.io.File

class DiscoveryTest {
    @get:Rule
    val tmp = TemporaryFolder()

    private fun discovery(subvisorHome: String?, userHome: String = tmp.root.path) =
        DaemonDiscovery(env = { name -> if (name == "SUBVISOR_HOME") subvisorHome else null }, userHome = { userHome })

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
    fun subvisorHomeIsHonoured() {
        val user = tmp.newFolder("user")
        val custom = tmp.newFolder("custom")
        assertEquals(custom.toPath(), discovery(custom.path, user.path).subvisorHome())
        assertEquals(user.toPath().resolve(".subvisor"), discovery(null, user.path).subvisorHome())
        assertEquals("empty SUBVISOR_HOME is unset", user.toPath().resolve(".subvisor"), discovery("", user.path).subvisorHome())

        File(custom, "daemon.json").writeText("""{"port":1,"token":"a","pid":1,"version":"v"}""")
        assertEquals(1L, discovery(custom.path, user.path).read()?.port)
        assertNull("reads \$SUBVISOR_HOME, not ~/.subvisor", discovery(null, user.path).read())
    }
}
