//! Only a newly elected launcher waits for a previous session to release
//! its handle. Probes, updates, IPC forwarding and ordinary Play stay immediate.
use super::InstallBusy;
use anyhow::Result;
use std::time::Duration;

pub(super) fn wait_for_session(
    mut acquire: impl FnMut() -> Result<()>,
    elapsed: impl Fn() -> Duration,
    mut sleep: impl FnMut(Duration),
) -> Result<()> {
    loop {
        match acquire() {
            Err(error) if error.is::<InstallBusy>() => {
                let left = Duration::from_secs(2).saturating_sub(elapsed());
                if left.is_zero() {
                    return Err(error);
                }
                sleep(left.min(Duration::from_millis(50)));
            }
            result => return result,
        }
    }
}

// The startup error goes straight to a native dialog, before the webview loads.
pub(super) fn busy_message(tag: &str) -> &'static str {
    let locale = tag.to_ascii_lowercase().replace('_', "-");
    match locale.split('-').next().unwrap_or_default() {
        "ar" => "لا يمكن فتح VODKA لأن الجلسة قيد الاستخدام. أغلق اللعبة وأي مشغّل آخر ثم أعد المحاولة. إذا كانا مغلقين، فأعد تشغيل الكمبيوتر.",
        "de" => "Die VODKA-Sitzung ist belegt. Schließe das Spiel und andere Launcher-Fenster und versuche es erneut. Ist alles geschlossen, starte den PC neu.",
        "es" => "La sesión de VODKA está en uso. Cierra el juego y cualquier otro lanzador e inténtalo de nuevo. Si ya están cerrados, reinicia el equipo.",
        "fr" => "La session VODKA est occupée. Fermez le jeu et les autres lanceurs, puis réessayez. Si tout est fermé, redémarrez le PC.",
        "it" => "La sessione di VODKA è in uso. Chiudi il gioco e le altre finestre del launcher e riprova. Se è già tutto chiuso, riavvia il PC.",
        "ja" => "VODKA のセッションは使用中です。ゲームと他のランチャーを閉じて、もう一度お試しください。すでに閉じている場合は PC を再起動してください。",
        "ko" => "VODKA 세션이 사용 중입니다. 게임과 다른 런처를 닫고 다시 시도하세요. 이미 닫았다면 PC를 다시 시작하세요.",
        "pl" => "Sesja VODKA jest zajęta. Zamknij grę i pozostałe okna programu uruchamiającego i spróbuj ponownie. Jeśli są już zamknięte, uruchom ponownie komputer.",
        "pt" => "A sessão do VODKA está em uso. Feche o jogo e os outros inicializadores e tente novamente. Se já estiverem fechados, reinicie o computador.",
        "ru" => "Сеанс VODKA занят. Закройте игру и другие окна запуска и повторите попытку. Если всё уже закрыто, перезагрузите компьютер.",
        "tr" => "VODKA oturumu kullanımda. Oyunu ve diğer başlatıcıları kapatıp tekrar deneyin. Zaten kapalıysa bilgisayarı yeniden başlatın.",
        "zh" if locale.split('-').any(|part| matches!(part, "hant" | "tw" | "hk" | "mo")) =>
            "VODKA 工作階段正在使用中。請關閉遊戲和其他啟動器後再試一次。若已關閉，請重新啟動電腦。",
        "zh" => "VODKA 会话正在使用中。请关闭游戏和其他启动器后重试。如果已经关闭，请重启电脑。",
        _ => "The VODKA session is already in use. Close the game and any other launcher windows, then try again. If they are already closed, restart your PC.",
    }
}

#[test]
fn session_wait_only_retries_contention_and_stops_at_two_seconds() {
    use std::cell::Cell;
    let time = Cell::new(Duration::ZERO);
    let sleep = |delay| time.set(time.get() + delay);
    let busy = || Err(InstallBusy("busy".into()).into());
    wait_for_session(
        || if time.get().is_zero() { busy() } else { Ok(()) },
        || time.get(),
        sleep,
    ).unwrap();
    assert_eq!(time.get(), Duration::from_millis(50));
    time.set(Duration::ZERO);
    assert!(wait_for_session(busy, || time.get(), sleep).unwrap_err().is::<InstallBusy>());
    assert_eq!(time.get(), Duration::from_secs(2));
    assert!(wait_for_session(|| anyhow::bail!("permission"), || Duration::ZERO, |_| panic!()).is_err());
    assert_eq!(busy_message("zh_Hant_HK"), busy_message("zh-TW"));
    assert_ne!(busy_message("zh-TW"), busy_message("zh-CN"));
}
