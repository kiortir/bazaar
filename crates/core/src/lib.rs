pub const APP_NAME: &str = "kiotalk";

pub mod files;
pub mod invite;
pub mod settings;

#[cfg(test)]
mod tests {
    #[test]
    fn app_name_is_kiotalk() {
        assert_eq!(super::APP_NAME, "kiotalk");
    }
}
