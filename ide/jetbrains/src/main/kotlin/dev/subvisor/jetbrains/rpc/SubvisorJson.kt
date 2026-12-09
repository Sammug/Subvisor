package dev.subvisor.jetbrains.rpc

import kotlinx.serialization.json.Json

/** The one JSON configuration for everything the plugin sends to or reads from the daemon. */
object SubvisorJson {
    val json: Json = Json {
        // Newer daemons may add fields; events stored by older daemons may lack newer ones.
        ignoreUnknownKeys = true
        // Absent optional fields decode as null and are not written back as `null`.
        explicitNulls = false
        // An unknown enum value in an optional field decodes as absent instead of failing.
        coerceInputValues = true
        encodeDefaults = true
    }
}
