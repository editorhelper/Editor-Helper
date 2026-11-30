//! Аргументы командной строки (те же, что у C# `SetupArguments.cs`; их передаёт
//! клиент при автообновлении — `eh_client::updates::launch_update`):
//!   (нет)               мастер установки
//!   --uninstall         деинсталлятор
//!   --update            автообновление: без мастера, поверх текущей установки, затем запуск
//!   --wait-pid N        сначала дождаться выхода процесса N (приложения, начавшего обновление)
//!   --install-dir PATH  папка установки (по умолчанию — где стоит сейчас)
//!   --no-register       без реестра и ярлыков
//!   --no-launch         не запускать приложение в конце
//!   --self-check        проверка вшитого payload без окна (код выхода)

#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct SetupArgs {
    pub uninstall: bool,
    pub update: bool,
    pub wait_pid: Option<u32>,
    pub install_dir: Option<String>,
    pub no_register: bool,
    pub no_launch: bool,
    pub self_check: bool,
}

impl SetupArgs {
    pub fn parse<I: IntoIterator<Item = String>>(args: I) -> SetupArgs {
        let list: Vec<String> = args.into_iter().collect();
        let mut r = SetupArgs::default();
        let mut i = 0;
        while i < list.len() {
            match list[i].to_lowercase().as_str() {
                "--uninstall" => r.uninstall = true,
                "--update" => r.update = true,
                "--no-register" => r.no_register = true,
                "--no-launch" => r.no_launch = true,
                "--self-check" => r.self_check = true,
                "--wait-pid" if i + 1 < list.len() => {
                    if let Ok(pid) = list[i + 1].parse() {
                        r.wait_pid = Some(pid);
                        i += 1;
                    }
                }
                "--install-dir" if i + 1 < list.len() => {
                    r.install_dir = Some(list[i + 1].clone());
                    i += 1;
                }
                _ => {}
            }
            i += 1;
        }
        r
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_client_update_command() {
        // Так запускает установщик eh_client::updates::launch_update
        let a = SetupArgs::parse(["--update", "--wait-pid", "4242", "--install-dir", r"C:\Program Files\Editor Helper"].map(String::from));
        assert_eq!(a, SetupArgs { update: true, wait_pid: Some(4242), install_dir: Some(r"C:\Program Files\Editor Helper".into()), ..Default::default() });
        let b = SetupArgs::parse(["--UNINSTALL", "--wait-pid", "x", "--install-dir"].map(String::from));
        assert!(b.uninstall && b.wait_pid.is_none() && b.install_dir.is_none());
    }
}
