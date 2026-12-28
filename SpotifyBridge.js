.pragma library

// Local workaround for the Omarchy bug where pluginShellForBarEntry() builds its
// PluginShellApi without _serviceLookup, so bar-widget plugins cannot reach
// their own service on replacement bars such as Station (yakumy.station).
// The bar widget asks serviceFor() first; when that is null, it reads the
// service published here. Both files import this script from their top level,
// so Quickshell loads one shared module instance for them.
var active = null

function publish(service) {
    active = service
    return service
}

function current() { return active }

function clear(service) { if (active === service) active = null }