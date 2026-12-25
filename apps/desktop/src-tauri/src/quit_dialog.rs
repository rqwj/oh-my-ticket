//! P3-ACC-6：退出 / 关窗的三按钮确认框。tauri-plugin-dialog 2.7.1 → rfd
//! 0.16.0 在无父窗口时走 `CFUserNotificationDisplayAlert`
//! （rfd `backend/macos/utils/user_alert.rs`），三个按钮都不绑定 Esc；有父窗口
//! 时走 NSAlert sheet，`addButtonWithTitle` 逐个加按钮、同样不设
//! keyEquivalent——NSAlert 只对标题恰为英文 "Cancel" 的按钮自动绑定 Esc。
//! macOS 上改为直接构造 NSAlert：按钮顺序 KEEP（首个 = Return）/ STOP /
//! CANCEL，并给「取消」显式设 keyEquivalent = Esc。其他平台保留插件路径。
//!
//! 线程：调用方都在主线程（RunEvent / WindowEvent 回调）。runModal 是嵌套
//! 事件循环——不在 tao 的事件回调里同步跑，而是投递到 GCD 主队列，下一轮
//! run loop 再弹（与插件「回调式」的语义一致：回调里再做隐藏 / 退出）。
//!
//! U10 / R33（CF8）：两处 on_choice 主体抽为 [`quit_action_close`] /
//! [`quit_action_exit`]——返回 [`QuitAction`] 的纯函数，闭包只执行动作；
//! 确认框附「同时停止终端会话」勾选（默认不勾——「全部停止」只停 headless
//! exec，终端由用户单独决定）。

/// 三按钮文案（review R2-6：首个按钮是 Return 默认键，放安全的「继续在
/// 后台运行」；「取消」= 不退出）。
pub const DIALOG_KEEP: &str = "继续在后台运行";
pub const DIALOG_STOP: &str = "全部停止后退出";
pub const DIALOG_CANCEL: &str = "取消";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum QuitChoice {
    Keep,
    Stop,
    Cancel,
}

/// CF8：on_choice 主体的纯函数产出——闭包按动作执行，不碰全局标志位
/// （QUIT_CONFIRMED 只由 run_quit_stop_worker 的 exit 前置位 / Keep 分支
/// 显式置位；§51 F-SP2-4 的时序契约由具名函数的单测承担，取代 lib.rs 的
/// 源码文本断言）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum QuitAction {
    /// 关窗分支的「继续在后台运行」：隐藏窗口、清 DIALOG_OPEN、不退出。
    Hide,
    /// ⌘Q 分支的「继续在后台运行」：置位 QUIT_CONFIRMED 并退出。
    ConfirmAndExit,
    /// 「全部停止后退出」（include_terminals = R33 勾选项；false 时只停
    /// headless exec）。动作本身不触碰 QUIT_CONFIRMED——置位由
    /// run_quit_stop_worker 的时序承担。
    StopThenExit { include_terminals: bool },
    /// 取消：清 DIALOG_OPEN，不退出。
    Dismiss,
}

/// CF8：关窗（CloseRequested）分支的 on_choice 主体（纯函数）。
pub fn quit_action_close(choice: QuitChoice, include_terminals: bool) -> QuitAction {
    match choice {
        QuitChoice::Keep => QuitAction::Hide,
        QuitChoice::Stop => QuitAction::StopThenExit { include_terminals },
        QuitChoice::Cancel => QuitAction::Dismiss,
    }
}

/// CF8：⌘Q（ExitRequested）分支的 on_choice 主体（纯函数）。
pub fn quit_action_exit(choice: QuitChoice, include_terminals: bool) -> QuitAction {
    match choice {
        QuitChoice::Keep => QuitAction::ConfirmAndExit,
        QuitChoice::Stop => QuitAction::StopThenExit { include_terminals },
        QuitChoice::Cancel => QuitAction::Dismiss,
    }
}

/// NSAlert 返回码 → 三选一。1000 / 1001 / 1002 = NSAlertFirst / Second /
/// ThirdButtonReturn（按添加顺序）；其余按安全方向归 Cancel。
pub fn choice_from_response(response: isize) -> QuitChoice {
    match response {
        1000 => QuitChoice::Keep,
        1001 => QuitChoice::Stop,
        _ => QuitChoice::Cancel,
    }
}

#[cfg(target_os = "macos")]
pub fn confirm_quit_dialog<F>(
    _app: &tauri::AppHandle,
    title: String,
    message: String,
    checkbox: Option<String>,
    on_choice: F,
) where
    F: FnOnce(QuitChoice, bool) + Send + 'static,
{
    dispatch2::DispatchQueue::main().exec_async(move || {
        let Some(mtm) = objc2::MainThreadMarker::new() else {
            // 不可达：主队列的任务必在主线程上执行；按安全方向不退出
            on_choice(QuitChoice::Cancel, false);
            return;
        };
        let (choice, checked) = run_alert(mtm, &title, &message, checkbox.as_deref());
        on_choice(choice, checked);
    });
}

#[cfg(target_os = "macos")]
fn run_alert(
    mtm: objc2::MainThreadMarker,
    title: &str,
    message: &str,
    checkbox: Option<&str>,
) -> (QuitChoice, bool) {
    use objc2_app_kit::{NSAlert, NSAlertStyle, NSButton, NSControlStateValueOn};
    use objc2_foundation::NSString;
    let alert = NSAlert::new(mtm);
    alert.setAlertStyle(NSAlertStyle::Warning);
    alert.setMessageText(&NSString::from_str(title));
    alert.setInformativeText(&NSString::from_str(message));
    let _keep = alert.addButtonWithTitle(&NSString::from_str(DIALOG_KEEP));
    let _stop = alert.addButtonWithTitle(&NSString::from_str(DIALOG_STOP));
    let cancel = alert.addButtonWithTitle(&NSString::from_str(DIALOG_CANCEL));
    cancel.setKeyEquivalent(&NSString::from_str("\u{1b}"));
    // R33：可选的「同时停止终端会话」勾选（默认不勾）——checkboxWithTitle
    // 造出来就是 Switch 形态
    let checkbox_button = checkbox.map(|label| {
        // checkboxWithTitle 造出来就是 Switch 形态
        // SAFETY: 主线程（MainThreadMarker）；target/action 为 None（纯状态
        // 勾选，无回调），符合 AppKit 契约
        let button = unsafe {
            NSButton::checkboxWithTitle_target_action(&NSString::from_str(label), None, None, mtm)
        };
        alert.setAccessoryView(Some(&button));
        button
    });
    let choice = choice_from_response(alert.runModal());
    let checked = checkbox_button
        .map(|button| button.state() == NSControlStateValueOn)
        .unwrap_or(false);
    (choice, checked)
}

#[cfg(not(target_os = "macos"))]
pub fn confirm_quit_dialog<F>(
    app: &tauri::AppHandle,
    title: String,
    message: String,
    _checkbox: Option<String>,
    on_choice: F,
) where
    F: FnOnce(QuitChoice, bool) + Send + 'static,
{
    use tauri_plugin_dialog::{DialogExt, MessageDialogButtons, MessageDialogResult};
    app.dialog()
        .message(message)
        .title(title)
        .buttons(MessageDialogButtons::YesNoCancelCustom(
            DIALOG_KEEP.into(),
            DIALOG_STOP.into(),
            DIALOG_CANCEL.into(),
        ))
        .show_with_result(move |result| {
            let choice = match result {
                MessageDialogResult::Custom(label) if label == DIALOG_KEEP => QuitChoice::Keep,
                MessageDialogResult::Custom(label) if label == DIALOG_STOP => QuitChoice::Stop,
                MessageDialogResult::Yes => QuitChoice::Keep,
                MessageDialogResult::No => QuitChoice::Stop,
                _ => QuitChoice::Cancel,
            };
            // 插件对话框没有勾选控件——R33 的勾选项仅 macOS NSAlert 提供
            on_choice(choice, false)
        });
}

#[cfg(test)]
mod tests {
    use super::*;

    /// P3-ACC-6：NSAlert 返回码按按钮**添加顺序**映射——1000 = 第一个（KEEP，
    /// Return 默认键）、1001 = 第二个（STOP）、1002 = 第三个（CANCEL，Esc）；
    /// 未知返回码按安全方向归 Cancel（不退出）。
    #[test]
    fn quit_dialog_maps_alert_responses_safely() {
        assert_eq!(choice_from_response(1000), QuitChoice::Keep);
        assert_eq!(choice_from_response(1001), QuitChoice::Stop);
        assert_eq!(choice_from_response(1002), QuitChoice::Cancel);
        assert_eq!(choice_from_response(-1000), QuitChoice::Cancel);
        assert_eq!(choice_from_response(0), QuitChoice::Cancel);
    }

    /// CF8：关窗分支的动作映射——Keep → Hide（不退出、清 DIALOG_OPEN）；
    /// Stop → StopThenExit（携带 R33 勾选）；Cancel → Dismiss。
    #[test]
    fn close_branch_actions() {
        assert_eq!(quit_action_close(QuitChoice::Keep, false), QuitAction::Hide);
        assert_eq!(
            quit_action_close(QuitChoice::Stop, false),
            QuitAction::StopThenExit {
                include_terminals: false
            }
        );
        assert_eq!(
            quit_action_close(QuitChoice::Stop, true),
            QuitAction::StopThenExit {
                include_terminals: true
            }
        );
        assert_eq!(
            quit_action_close(QuitChoice::Cancel, true),
            QuitAction::Dismiss
        );
    }

    /// CF8：⌘Q 分支——Keep 是「确认退出」（QUIT_CONFIRMED + exit）；Stop 同
    /// 关窗分支；Cancel → Dismiss。动作枚举本身不携带任何标志位操作。
    #[test]
    fn exit_branch_actions() {
        assert_eq!(
            quit_action_exit(QuitChoice::Keep, false),
            QuitAction::ConfirmAndExit
        );
        assert_eq!(
            quit_action_exit(QuitChoice::Stop, true),
            QuitAction::StopThenExit {
                include_terminals: true
            }
        );
        assert_eq!(
            quit_action_exit(QuitChoice::Cancel, false),
            QuitAction::Dismiss
        );
    }
}
