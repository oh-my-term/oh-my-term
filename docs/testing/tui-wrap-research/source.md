# Wrap research

English paragraph: Alpha bravo charlie delta echo foxtrot golf hotel india juliet kilo lima mike november oscar papa quebec romeo sierra tango uniform victor whiskey xray yankee zulu. The next sentence belongs to the same paragraph.

中文段落：这段话用于观察中文与 English 混排时的折行，保留真实的空格，不给中文自动增加空格。重复一次：中文和 English words 的宽度不同，不能拿字符串长度代替终端列数。

Raw URL: https://example.com/alpha-bravo/charlie-delta/echo-foxtrot/golf-hotel/india-juliet/kilo-lima/mike-november?first=1234567890&second=abcdefghijklmnopqrstuvwxyz#section-long

URL with prose: https://example.com/a-very-long-path-segment-that-needs-wrapping/download.apk then continue with ordinary English prose on the same paragraph.

[Friendly link label](https://example.com/linked/alpha-bravo/charlie-delta/echo-foxtrot/golf-hotel/india-juliet/download.apk)

CJK URL: https://example.com/wiki/中文路径/这是一个很长的链接路径/测试段落折行/继续测试（说明文字）

Encoded URL: https://example.com/%E4%B8%AD%E6%96%87%20space/long-long-long-long-long-long-long-long?key=a%2Fb%26c#fragment

Path: /tmp/wrap-research/alpha-bravo/charlie-delta/echo-foxtrot/golf-hotel/india-juliet/source-file.ts:123:45

- First list item has a long paragraph with ordinary English words and a https://example.com/list/long-long-long-long-long-long-long-url embedded within it.
- Second list item stays separate.
  - Nested list item has another long sentence containing words which should retain their spaces after wrapping.

> A quote contains ordinary words and a https://example.com/quote/long-long-long-long-long-long-long-url followed by more prose.

```python
def example():
    message = "Alpha bravo charlie delta echo foxtrot golf hotel india juliet kilo lima mike november"
    return message
```

```diff
- removed_line = "alpha bravo charlie delta echo foxtrot golf hotel india juliet"
+ added_line = "kilo lima mike november oscar papa quebec romeo sierra tango"
```

| Name | Value |
| --- | --- |
| link | https://example.com/table/alpha-bravo/charlie-delta/echo-foxtrot/golf-hotel/download.apk |
| description | Alpha bravo charlie delta echo foxtrot golf hotel india juliet |

Hard break first line.  
Hard break second line.

Adjacent links: https://example.com/first and https://example.com/second

WRAP_CASE_DONE
