use rhetsim_cpu_x86::console::*;

#[test]
fn strips_leading_screen_clear() {
    let mut filter = ConsoleFilter::new();
    let output = filter.filter(b"\x1b[2J\x1b[001;001H\x1b[=3hBdsDxe\r\n");
    assert_eq!(output, b"BdsDxe\r\n");
}

#[test]
fn strips_leading_clear_split_across_chunks() {
    let mut filter = ConsoleFilter::new();
    assert_eq!(filter.filter(b"\x1b[2"), b"");
    assert_eq!(filter.filter(b"J\x1b[001;001Hx"), b"x");
}

#[test]
fn strips_resize_request() {
    let mut filter = ConsoleFilter::new();
    let output = filter.filter(b"\x1b[2J\x1b[8;056;240tBdsDxe\r\n");
    assert_eq!(output, b"BdsDxe\r\n");
}

#[test]
fn keeps_later_control_sequences() {
    let mut filter = ConsoleFilter::new();
    let input = b"text\x1b[2J\x1b[=3h\x1b[8;5Hmore";
    assert_eq!(filter.filter(input), input);
}

#[test]
fn strips_request_split_across_chunks() {
    let mut filter = ConsoleFilter::new();
    assert_eq!(filter.filter(b"before\x1b[8;05"), b"before");
    assert_eq!(filter.filter(b"6;240tafter"), b"after");
}

#[test]
fn releases_partial_prefix_that_is_not_a_request() {
    let mut filter = ConsoleFilter::new();
    assert_eq!(filter.filter(b"x\x1b[8;"), b"x");
    assert_eq!(filter.filter(b"5Hy"), b"\x1b[8;5Hy");
}
