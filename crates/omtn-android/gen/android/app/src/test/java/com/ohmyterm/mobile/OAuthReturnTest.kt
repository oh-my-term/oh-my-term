package com.ohmyterm.mobile

import org.junit.Assert.assertEquals
import org.junit.Assert.assertTrue
import org.junit.Test

/** issue #16 W1-01 step 2: the `omt-oauth://` return link parser. */
class OAuthReturnTest {
  private val state = "0123456789abcdef".repeat(4)

  private fun handoff(code: String) = OAuthReturn.Handoff(code = code, state = state)

  private fun rejected(link: String?) {
    assertEquals(OAuthReturn.Rejected, OAuthReturnParser.parse(link))
  }

  // ---- the link the callback page builds ---------------------------------

  @Test
  fun callbackLinkWithCodeAndStateHandsBothBack() {
    assertEquals(handoff("abc.DEF-_~"), OAuthReturnParser.parse("omt-oauth://callback?code=abc.DEF-_~&state=$state"))
  }

  @Test
  fun codeIsPercentDecodedLikeThePageEncodedIt() {
    // encodeURIComponent on the page; characters the code may legally carry.
    val code = "x/y?a=b&c=d+e:f@g,h;i=j"
    val encoded = "x%2Fy%3Fa%3Db%26c%3Dd%2Be%3Af%40g%2Ch%3Bi%3Dj"
    assertEquals(handoff(code), OAuthReturnParser.parse("omt-oauth://callback?code=$encoded&state=$state"))
    // '+' is a literal plus, not a space (the page never sends form encoding).
    assertEquals(handoff("a+b"), OAuthReturnParser.parse("omt-oauth://callback?code=a+b&state=$state"))
    // Lower-case hex escapes decode the same way.
    assertEquals(handoff("/"), OAuthReturnParser.parse("omt-oauth://callback?code=%2f&state=$state"))
  }

  @Test
  fun schemeAndHostAreMatchedIgnoringCase() {
    assertEquals(handoff("c"), OAuthReturnParser.parse("OMT-OAUTH://Callback?code=c&state=$state"))
  }

  @Test
  fun theLargestCodeIsAcceptedAndOneByteMoreIsNot() {
    val max = "a".repeat(4096)
    assertEquals(handoff(max), OAuthReturnParser.parse("omt-oauth://callback?code=$max&state=$state"))
    rejected("omt-oauth://callback?code=${max}a&state=$state")
    // The bound is on decoded bytes: one escaped byte still counts once.
    assertEquals(handoff("/".repeat(1024) + "a".repeat(3072)),
      OAuthReturnParser.parse("omt-oauth://callback?code=${"%2F".repeat(1024)}${"a".repeat(3072)}&state=$state"))
    // …and a fully escaped legal code is not cut off by the whole-link bound.
    assertEquals(handoff("/".repeat(4096)),
      OAuthReturnParser.parse("omt-oauth://callback?code=${"%2F".repeat(4096)}&state=$state"))
  }

  @Test
  fun upperCaseHexStateIsKeptExactlyAsSent() {
    val upper = "ABCDEF0123456789".repeat(4)
    assertEquals(
      OAuthReturn.Handoff(code = "c", state = upper),
      OAuthReturnParser.parse("omt-oauth://callback?code=c&state=$upper"),
    )
  }

  // ---- the older hop --------------------------------------------------------

  @Test
  fun theDoneHopIsStillRecognisedAndCarriesNothing() {
    assertEquals(OAuthReturn.Done, OAuthReturnParser.parse("omt-oauth://done?state=$state"))
    assertEquals(OAuthReturn.Done, OAuthReturnParser.parse("omt-oauth://done"))
    assertEquals(OAuthReturn.Done, OAuthReturnParser.parse("OMT-OAUTH://DONE?x=1"))
  }

  // ---- everything else is dropped ------------------------------------------

  @Test
  fun otherSchemesAndHostsAreRejected() {
    rejected(null)
    rejected("")
    rejected("https://callback?code=c&state=$state")
    rejected("omt-oauths://callback?code=c&state=$state")
    rejected("xomt-oauth://callback?code=c&state=$state")
    rejected("omt-oauth://cb?code=c&state=$state")
    rejected("omt-oauth://")
    rejected("omt-oauth://callback.evil?code=c&state=$state")
    rejected("omt-oauth://user@callback?code=c&state=$state")
    rejected("omt-oauth://callback:443?code=c&state=$state")
  }

  @Test
  fun callbackNeedsExactlyAQueryNothingElse() {
    rejected("omt-oauth://callback")
    rejected("omt-oauth://callback?")
    rejected("omt-oauth://callback/")
    rejected("omt-oauth://callback/x?code=c&state=$state")
    rejected("omt-oauth://callback?code=c&state=$state#frag")
    rejected("omt-oauth://callback?code=c&state=$state/")
  }

  @Test
  fun parameterNamesAreExactAndEachAppearsOnce() {
    rejected("omt-oauth://callback?state=$state") // no code
    rejected("omt-oauth://callback?code=c") // no state
    rejected("omt-oauth://callback?code=c1&code=c2&state=$state")
    rejected("omt-oauth://callback?code=c&state=$state&state=$state")
    rejected("omt-oauth://callback?code=c&state=$state&x=1")
    rejected("omt-oauth://callback?code=c&state=$state&")
    rejected("omt-oauth://callback?code=c&state=$state&")
    rejected("omt-oauth://callback?code=c&state=$state&&")
    rejected("omt-oauth://callback?Code=c&state=$state")
    rejected("omt-oauth://callback?code=c&STATE=$state")
    rejected("omt-oauth://callback?code=c&state=$state&code=c")
    rejected("omt-oauth://callback?authCode=c&state=$state")
    rejected("omt-oauth://callback?code&state=$state")
    rejected("omt-oauth://callback?=c&state=$state")
  }

  @Test
  fun theStateMustBePlainHexOfTheServerLength() {
    rejected("omt-oauth://callback?code=c&state=")
    rejected("omt-oauth://callback?code=c&state=${state.substring(1)}")
    rejected("omt-oauth://callback?code=c&state=${state}0")
    rejected("omt-oauth://callback?code=c&state=${"g".repeat(64)}")
    rejected("omt-oauth://callback?code=c&state=${"z".repeat(64)}")
    rejected("omt-oauth://callback?code=c&state=%30${state.substring(1)}")
    rejected("omt-oauth://callback?code=c&state=${state}%00")
    rejected("omt-oauth://callback?code=c&state=${state}%0a")
  }

  @Test
  fun theCodeMustBeNonEmptyPlainPathQueryText() {
    rejected("omt-oauth://callback?code=&state=$state")
    rejected("omt-oauth://callback?code=a%25b&state=$state") // decodes to a percent sign
    rejected("omt-oauth://callback?code=a%zz&state=$state")
    rejected("omt-oauth://callback?code=a%2&state=$state")
    rejected("omt-oauth://callback?code=%&state=$state")
    rejected("omt-oauth://callback?code=%FF&state=$state") // not UTF-8
    rejected("omt-oauth://callback?code=%C3&state=$state") // truncated UTF-8
    rejected("omt-oauth://callback?code=a%0Ab&state=$state") // newline
    rejected("omt-oauth://callback?code=a%00b&state=$state")
    rejected("omt-oauth://callback?code=a%3Cscript%3E&state=$state") // <script>
    rejected("omt-oauth://callback?code=a%22b&state=$state") // quote
    rejected("omt-oauth://callback?code=a%5Cb&state=$state") // backslash
    rejected("omt-oauth://callback?code=a%20b&state=$state") // space
    rejected("omt-oauth://callback?code=%C3%A9&state=$state") // non-ASCII
    rejected("omt-oauth://callback?code=a%23b&state=$state") // '#'
    rejected("omt-oauth://callback?code=a%5Bb&state=$state") // '['
  }

  @Test
  fun theLinkItselfMustBePrintableAscii() {
    rejected(" omt-oauth://callback?code=c&state=$state")
    rejected("omt-oauth://callback?code=c&state=$state ")
    rejected("omt-oauth://callback?code=c\n&state=$state")
    rejected("omt-oauth://callback?code=é&state=$state")
    rejected("omt-oauth://callback?code=c&state=$state\u0000")
    rejected("omt-oauth://callback?code=" + "a".repeat(16384) + "&state=$state")
  }

  @Test
  fun harmlessRandomLinksUnderTheSchemeAreRejectedWithoutThrowing() {
    for (link in listOf(
      "omt-oauth://?code=c&state=$state",
      "omt-oauth://callback?code=%E2%98%83&state=$state",
      "omt-oauth://callback?====&state=$state",
      "omt-oauth://callback?&&&&",
      "omt-oauth://%63allback?code=c&state=$state", // percent-encoded host
      "omt-oauth://callback?code=c&state=$state?",
    )) {
      assertEquals(link, OAuthReturn.Rejected, OAuthReturnParser.parse(link))
    }
    assertTrue(OAuthReturnParser.parse("omt-oauth://callback?code=c&state=$state") is OAuthReturn.Handoff)
  }
}
