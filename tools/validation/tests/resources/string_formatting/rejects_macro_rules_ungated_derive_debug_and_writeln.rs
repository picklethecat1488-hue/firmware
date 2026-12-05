macro_rules! bad_subcommand {
    ($name:ident) => {
        #[derive(Clone, Copy, Debug)]
        pub enum $name {
            A,
        }
    };
}

macro_rules! bad_print {
    ($w:expr) => {
        let _ = core::writeln!($w, "hello");
    };
}
