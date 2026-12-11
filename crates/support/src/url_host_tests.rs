use super::host_of;

#[test]
fn host_of_parses_urls_and_ports_exactly() {
    for (url, host, port) in [
        ("https://Example.COM/a", "example.com", 443),
        ("HTTP://example.com", "example.com", 80),
        ("https://example.com:443/", "example.com", 443),
        ("https://example.com:8080/", "example.com", 8080),
        ("http://example.com:80", "example.com", 80),
        ("https://api.example.com/", "api.example.com", 443),
        ("https://example.com:65535/", "example.com", 65535),
        ("https://example.com:65534/", "example.com", 65534),
        ("https://example.com:0/", "example.com", 0),
        ("https://example.com:1/", "example.com", 1),
        ("https://example.com:/", "example.com", 443),
        ("https://user:pw@example.com/", "example.com", 443),
        ("http://[::1]:8080/", "::1", 8080),
        ("http://[::1]/", "::1", 80),
        ("https://example.com/a?q=1#f", "example.com", 443),
        ("https://example.com/b?other=2", "example.com", 443),
        ("http://a.com\\@evil.com", "evil.com", 80),
    ] {
        assert_eq!(host_of(url), Some((host.into(), port)), "{url}");
    }
    for url in [
        "example.com",
        "ftp://example.com/",
        "https:///x",
        "https://",
        "mailto:a@b.c",
        "https://example.com:65536/",
        "https://example.com:8x/",
        "https://ex%41mple.com/",
        "https://exämple.com/",
        "http://:80/",
        "http://[::1",
        "http://[]/",
        "http://[::1]bad/",
        "http://a:b:c/",
        "http://example.com:-1/",
        "http://example.com:+1/",
        "http://exa mple.com/",
    ] {
        assert_eq!(host_of(url), None, "{url}");
    }
}

#[test]
fn host_of_accepts_and_refuses_the_lua_host_cases() {
    let accepts = [
        "https://example.com",
        "HTTP://Example.COM:8080/a?b#c",
        "http://[::1]:80/",
        "https://user@host.test/",
        "https://host.test:65535",
        "http://a.test:0",
        "http://a.test:",
        "https://a.test/?next=@b",
    ];
    for url in accepts {
        assert!(host_of(url).is_some(), "{url} reads as an http(s) URL");
    }
    let refusals = [
        "",
        "example.com",
        "ftp://a.test",
        "https://",
        "http://:80",
        "http://a.test:65536",
        "http://a.test:80x",
        "http://a b",
        "http://a%b",
        "https:/a.test",
        "https://exämple.test/",
        "http://[::1:80/",
        "http://[::1]80/",
        "http://a.test: 80",
    ];
    for url in refusals {
        assert_eq!(host_of(url), None, "{url} is not an http(s) URL");
    }
}
