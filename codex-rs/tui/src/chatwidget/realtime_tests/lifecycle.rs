//! Voice availability and replay close presentation.

use super::*;
use pretty_assertions::assert_eq;

#[tokio::test]
async fn normal_voice_close_renders_the_ended_message() {
    let (mut chat, _sender, mut events, _ops) = make_chatwidget_manual_with_sender().await;
    activate_voice(&mut chat);
    while events.try_recv().is_ok() {}

    chat.on_realtime_conversation_closed(Some("transport_closed".into()));

    commit_realtime_history_events(&mut chat, &mut events);
    let rendered = std::iter::from_fn(|| events.try_recv().ok())
        .filter_map(|event| match event {
            AppEvent::InsertHistoryCell(cell) => Some(
                cell.display_lines(/*width*/ 80)
                    .into_iter()
                    .map(|line| line.to_string())
                    .collect::<Vec<_>>()
                    .join("\n"),
            ),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("\n");
    insta::assert_snapshot!("voice_ended_message", rendered);
}

#[tokio::test]
async fn voice_settings_report_unsupported() {
    let (mut chat, _sender, mut events, mut ops) = make_chatwidget_manual_with_sender().await;

    chat.bottom_pane
        .set_composer_text("/voice settings".to_owned(), Vec::new(), Vec::new());
    chat.handle_key_event(crossterm::event::KeyCode::Enter.into());

    let cell = std::iter::from_fn(|| events.try_recv().ok())
        .find_map(|event| match event {
            AppEvent::InsertHistoryCell(cell) => Some(cell),
            _ => None,
        })
        .expect("expected voice availability error");
    let rendered = cell
        .display_lines(/*width*/ 200)
        .into_iter()
        .map(|line| line.to_string())
        .collect::<Vec<_>>()
        .join("\n");
    insta::assert_snapshot!(rendered, @"■ Voice conversations are not supported in ASM.");
    assert_eq!(
        chat.realtime_conversation.phase,
        RealtimeConversationPhase::Inactive
    );
    assert!(ops.try_recv().is_err());
}
