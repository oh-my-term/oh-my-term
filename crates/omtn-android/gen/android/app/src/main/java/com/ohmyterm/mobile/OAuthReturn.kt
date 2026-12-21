package com.ohmyterm.mobile

import java.io.ByteArrayOutputStream
import java.nio.ByteBuffer
import java.nio.charset.CharacterCodingException
import java.nio.charset.CodingErrorAction

/**
 * What an `omt-oauth://` link asks the shell to do (issue #16 W1-01 step 2).
 *
 *  - `omt-oauth://callback?code=…&state=…` — the system-browser sign-in
 *    handed its authorization code back. The page that started the flow
 *    takes it from here and redeems the state itself, so the browser that
 *    finished the consent can no longer park a result for whoever ran init.
 *  - `omt-oauth://done?…` — the older "bring the app back" hop. Nothing to
 *    deliver; Android foregrounding the Activity is the whole effect.
 *
 * Any other link under this scheme — or a malformed one — is ignored. Any
 * app or web page can open the scheme, so parsing is strict on purpose:
 * exact parameter names, exactly one `code` and one `state`, nothing else,
 * and both values in the shape the page and omts accept.
 *
 * No Android types here: plain JVM code, unit-tested on the host
 * (OAuthReturnTest.kt).
 */
sealed class OAuthReturn {
  data class Handoff(val code: String, val state: String) : OAuthReturn()

  object Done : OAuthReturn()

  object Rejected : OAuthReturn()
}

object OAuthReturnParser {
  private const val HOST_DONE = "done"
  private const val HOST_CALLBACK = "callback"

  /** Same bound as the exchange endpoint's `code` field. */
  private const val MAX_CODE_BYTES = 4096

  /**
   * Whole-link bound: the largest legal code (4096 characters) is at most
   * 12288 characters once percent-encoded, plus the state and the fixed
   * parts. Everything longer is dropped before any work is done on it.
   */
  private const val MAX_LINK_LENGTH = 16384

  // Server rule for the state (omts handler_oauth_json): 64 hex characters.
  private val STATE = Regex("^[0-9a-fA-F]{64}$")

  // The code after percent-decoding: RFC 3986 path/query characters minus
  // the percent sign (a value cannot hide a second encoding round), which
  // also rules out control characters and anything non-ASCII.
  private val CODE = Regex("^[A-Za-z0-9._~!$&'()*+,;=:@/?-]+$")

  fun parse(link: String?, dev: Boolean = false): OAuthReturn {
    val scheme = if (dev) "omt-oauth-dev://" else "omt-oauth://"
    if (link == null || link.isEmpty() || link.length > MAX_LINK_LENGTH) return OAuthReturn.Rejected
    // The whole link must be printable ASCII: browsers percent-encode
    // everything else, so raw non-ASCII, control characters or whitespace
    // mean the link was not built by the callback page.
    if (!link.all { it.code in 0x21..0x7E }) return OAuthReturn.Rejected
    if (!link.startsWith(scheme, ignoreCase = true)) return OAuthReturn.Rejected
    val rest = link.substring(scheme.length)
    val hostEnd = rest.indexOfFirst { it == '?' || it == '/' || it == '#' }
    val host = if (hostEnd < 0) rest else rest.substring(0, hostEnd)
    val tail = if (hostEnd < 0) "" else rest.substring(hostEnd)
    return when (host.lowercase()) {
      // The older hop never carried anything; keep accepting every shape of it.
      HOST_DONE -> OAuthReturn.Done
      HOST_CALLBACK -> parseCallback(tail)
      else -> OAuthReturn.Rejected
    }
  }

  private fun parseCallback(tail: String): OAuthReturn {
    // Exactly "?query": a path, a fragment or a bare host is not the shape.
    if (!tail.startsWith("?") || tail.indexOf('#') >= 0) return OAuthReturn.Rejected
    var code: String? = null
    var state: String? = null
    for (pair in tail.substring(1).split('&')) {
      val eq = pair.indexOf('=')
      // A parameter needs a name and a '='; anything but our two names is
      // not ours to interpret.
      if (eq <= 0) return OAuthReturn.Rejected
      val name = pair.substring(0, eq)
      val value = pair.substring(eq + 1)
      when (name) {
        "code" -> if (code == null) code = value else return OAuthReturn.Rejected
        "state" -> if (state == null) state = value else return OAuthReturn.Rejected
        else -> return OAuthReturn.Rejected
      }
    }
    val rawCode = code ?: return OAuthReturn.Rejected
    // The state is hex already; a percent-encoded one is not the page's.
    val rawState = state ?: return OAuthReturn.Rejected
    if (!STATE.matches(rawState)) return OAuthReturn.Rejected
    val decoded = percentDecode(rawCode) ?: return OAuthReturn.Rejected
    if (decoded.isEmpty() || decoded.toByteArray(Charsets.UTF_8).size > MAX_CODE_BYTES) {
      return OAuthReturn.Rejected
    }
    if (!CODE.matches(decoded)) return OAuthReturn.Rejected
    return OAuthReturn.Handoff(code = decoded, state = rawState)
  }

  /** Strict UTF-8 percent-decoding; `+` stays a literal `+`. Null = malformed. */
  private fun percentDecode(raw: String): String? {
    val out = ByteArrayOutputStream(raw.length)
    var i = 0
    while (i < raw.length) {
      val c = raw[i]
      if (c != '%') {
        out.write(c.code)
        i += 1
        continue
      }
      // Two hex digits must follow.
      if (i + 2 >= raw.length) return null
      val hi = Character.digit(raw[i + 1].code, 16)
      val lo = Character.digit(raw[i + 2].code, 16)
      if (hi < 0 || lo < 0) return null
      out.write((hi shl 4) or lo)
      i += 3
    }
    val decoder = Charsets.UTF_8.newDecoder()
      .onMalformedInput(CodingErrorAction.REPORT)
      .onUnmappableCharacter(CodingErrorAction.REPORT)
    return try {
      decoder.decode(ByteBuffer.wrap(out.toByteArray())).toString()
    } catch (e: CharacterCodingException) {
      null
    }
  }
}
