// Fixture PAC file modelled on a typical corporate setup.
function FindProxyForURL(url, host) {
  if (isPlainHostName(host)) return "DIRECT";
  if (dnsDomainIs(host, ".corp.example") || shExpMatch(host, "*.internal.test")) return "DIRECT";
  if (isInNet(host, "10.0.0.0", "255.0.0.0")) return "DIRECT";
  if (shExpMatch(host, "*.cdn.net")) return "SOCKS socks.corp:1080";
  if (url.substring(0, 5) === "ws://") return "PROXY proxy1.corp:3128";
  return "PROXY proxy1.corp:3128; PROXY proxy2.corp:3128; DIRECT";
}
