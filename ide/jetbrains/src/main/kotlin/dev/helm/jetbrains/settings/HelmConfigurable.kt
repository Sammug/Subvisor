package dev.helm.jetbrains.settings

import com.intellij.openapi.application.EDT
import com.intellij.openapi.components.service
import com.intellij.openapi.diagnostic.logger
import com.intellij.openapi.options.BoundSearchableConfigurable
import com.intellij.openapi.ui.DialogPanel
import com.intellij.openapi.ui.validation.DialogValidation
import com.intellij.ui.components.JBTextField
import com.intellij.ui.dsl.builder.COLUMNS_LARGE
import com.intellij.ui.dsl.builder.COLUMNS_SHORT
import com.intellij.ui.dsl.builder.bindIntText
import com.intellij.ui.dsl.builder.bindSelected
import com.intellij.ui.dsl.builder.bindText
import com.intellij.ui.dsl.builder.columns
import com.intellij.ui.dsl.builder.panel
import com.intellij.ui.dsl.builder.MutableProperty
import dev.helm.jetbrains.HelmBundle
import dev.helm.jetbrains.rpc.ConnState
import dev.helm.jetbrains.rpc.HelmConnection
import dev.helm.jetbrains.rpc.call
import dev.helm.protocol.Settings
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.cancel
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext
import kotlinx.serialization.json.JsonObject

/** Settings | Tools | Helm. The approval timeout is the daemon's (`settings.get/set`), the rest is [HelmSettings]. */
class HelmConfigurable : BoundSearchableConfigurable(
    HelmBundle.message("settings.display"), "dev.helm.jetbrains.settings", "dev.helm.jetbrains.settings",
) {
    private var scope: CoroutineScope? = null
    private var timeout = 30
    private var loadedTimeout: Int? = null
    private var approvalsAvailable: Boolean? = null
    private lateinit var timeoutField: JBTextField

    override fun createPanel(): DialogPanel {
        val s = HelmSettings.getInstance()
        val connection = service<HelmConnection>()
        val cs = CoroutineScope(SupervisorJob() + Dispatchers.Default).also { scope = it }
        val connected = connection.state.value is ConnState.Connected
        lateinit var dialog: DialogPanel
        dialog = panel {
            row(HelmBundle.message("settings.helmdPath")) {
                textField().columns(COLUMNS_LARGE).bindText(s::helmdPath)
            }
            row { checkBox(HelmBundle.message("settings.autoStart")).bindSelected(s::autoStart) }
            row(HelmBundle.message("settings.defaultModel")) {
                textField().columns(COLUMNS_SHORT).bindText(s::defaultModel)
            }
            row { checkBox(HelmBundle.message("settings.showAllProjects")).bindSelected(s::showAllProjects) }
            row(HelmBundle.message("settings.approvalTimeout")) {
                timeoutField = intTextField(0..MAX_TIMEOUT).columns(COLUMNS_SHORT)
                    .bindIntText(MutableProperty({ timeout }, { timeout = it }))
                    .enabled(connected)
                    .component
                if (!connected) comment(HelmBundle.message("settings.approvalTimeout.disconnected"))
            }
        }
        if (connected) {
            cs.launch {
                val current = runCatching { connection.call<JsonObject, Settings>("settings.get", JsonObject(emptyMap())) }
                    .getOrNull() ?: return@launch
                withContext(Dispatchers.EDT) {
                    approvalsAvailable = current.approvalsAvailable
                    loadedTimeout = current.terminalApprovalTimeoutSecs.coerceIn(0, MAX_TIMEOUT.toLong()).toInt()
                    timeout = loadedTimeout!!
                    dialog.reset()
                }
            }
        }
        return dialog
    }

    override fun isModified(): Boolean = super.isModified() || timeoutChanged()

    private fun timeoutChanged(): Boolean = loadedTimeout != null && timeoutField.text.trim().toIntOrNull() != loadedTimeout

    override fun apply() {
        val pending = timeoutField.text.trim().toIntOrNull()?.takeIf { timeoutChanged() }
        super.apply()
        if (pending != null) {
            val cs = scope ?: return
            val connection = service<HelmConnection>()
            val keepAvailable = approvalsAvailable
            cs.launch {
                try {
                    // `approvalsAvailable` is read-only: sent back as read.
                    connection.call<Settings, Settings>("settings.set", Settings(keepAvailable, pending.toLong()))
                    withContext(Dispatchers.EDT) { loadedTimeout = pending }
                } catch (e: Exception) {
                    LOG.warn("settings.set failed", e)
                    dev.helm.jetbrains.ui.notifySettingsFailed(e.message ?: e.toString())
                }
            }
        }
    }

    override fun disposeUIResources() {
        scope?.cancel()
        scope = null
        super.disposeUIResources()
    }

    private companion object {
        const val MAX_TIMEOUT = 3600
        val LOG = logger<HelmConfigurable>()
    }
}
