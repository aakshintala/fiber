use super::public_text;

#[test]
fn labels_and_email_addresses_leave_the_public_text() {
    let text = "credential work-acme: stored in credentials/fake/work-acme (key found)\n\
                no key for fake under work-acme: run `fiber login fake --as work-acme`\n\
                networks are fine\n\
                newest error: refused for bob.b+x@mail.example.org.\n";
    assert_eq!(
        public_text(text, &["work", "work-acme"]),
        "credential <label>: stored in credentials/fake/<label> (key found)\n\
         no key for fake under <label>: run `fiber login fake --as <label>`\n\
         networks are fine\n\
         newest error: refused for <email>.\n"
    );
}
