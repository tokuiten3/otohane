use otohane_foundation::product_code;

#[test]
fn the_registered_code_names_this_process() {
    assert_eq!(product_code::current(), "unregistered");
    product_code::register("first");
    product_code::register("first");
    assert_eq!(product_code::current(), "first");
    assert!(std::panic::catch_unwind(|| product_code::register("second")).is_err());
    assert_eq!(product_code::current(), "first");
}
