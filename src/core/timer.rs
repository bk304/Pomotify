use std::sync::{Mutex, OnceLock};
use std::time::Duration;

use tokio::sync::{mpsc, mpsc::UnboundedSender};

use crate::events::{CoreEvent, Phase, TimerState, TimerStatus};

use super::CoreUpdate;

pub(super) enum Command {
    Start,
    Pause,
    Resume,
    SkipPhase,
    Reset,
}

enum Callback {
    Tick {
        remaining: Duration,
        phase: Phase,
        running: bool,
    },
    SectionEnded(Phase),
}

// TrataTimer recebe function pointers, não closures. Este sender faz a ponte
// entre os callbacks estáticos do Trata e a tarefa Tokio que possui o timer.
// O projeto mantém uma única instância do timer/core por processo.
static CALLBACK_TX: OnceLock<Mutex<Option<UnboundedSender<Callback>>>> = OnceLock::new();

fn callback_sender() -> Option<UnboundedSender<Callback>> {
    CALLBACK_TX
        .get_or_init(|| Mutex::new(None))
        .lock()
        .ok()
        .and_then(|sender| sender.clone())
}

fn send_callback(callback: Callback) {
    if let Some(sender) = callback_sender() {
        let _ = sender.send(callback);
    }
}

fn count_down_callback(remaining: Duration, mode: &trata::trata::TimerMode, running: bool) {
    send_callback(Callback::Tick {
        remaining,
        phase: phase_from_mode(mode),
        running,
    });
}

fn section_ended_callback(mode: &trata::trata::TimerMode) {
    send_callback(Callback::SectionEnded(phase_from_mode(mode)));
}

fn phase_from_mode(mode: &trata::trata::TimerMode) -> Phase {
    match mode {
        trata::trata::TimerMode::Work => Phase::Work,
        trata::trata::TimerMode::ShortBreak => Phase::ShortBreak,
        trata::trata::TimerMode::LongBreak => Phase::LongBreak,
    }
}

fn make_timer(config: &trata::trata::Config) -> trata::trata::TrataTimer {
    trata::trata::TrataTimer::new(config, count_down_callback, section_ended_callback)
}

fn initial_state(config: &trata::trata::Config) -> TimerState {
    TimerState {
        phase: Phase::Work,
        remaining: Duration::from_secs(u64::from(config.work_length_minutes) * 60),
        status: TimerStatus::Idle,
    }
}

pub(super) async fn run(
    config: trata::trata::Config,
    mut command_rx: mpsc::Receiver<Command>,
    update_tx: mpsc::UnboundedSender<CoreUpdate>,
) {
    let (callback_tx, mut callback_rx) = mpsc::unbounded_channel();
    {
        let slot = CALLBACK_TX.get_or_init(|| Mutex::new(None));
        if let Ok(mut sender) = slot.lock() {
            *sender = Some(callback_tx);
        }
    }

    let mut timer = make_timer(&config);
    let mut state = initial_state(&config);
    let _ = update_tx.send(CoreUpdate::TimerState(state.clone()));

    let mut pump = tokio::time::interval(Duration::from_millis(30));
    pump.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);

    loop {
        tokio::select! {
            command = command_rx.recv() => {
                let Some(command) = command else {
                    break;
                };

                match command {
                    Command::Start => {
                        if state.status == TimerStatus::Idle {
                            timer.start_timer();
                            state.status = TimerStatus::Running;
                            let _ = update_tx.send(CoreUpdate::Event(CoreEvent::SessionStarted {
                                phase: state.phase,
                            }));
                            let _ = update_tx.send(CoreUpdate::TimerState(state.clone()));
                        } else if state.status == TimerStatus::Paused {
                            timer.play_pause_timer();
                            state.status = TimerStatus::Running;
                            let _ = update_tx.send(CoreUpdate::TimerState(state.clone()));
                        }
                    }
                    Command::Pause => {
                        if state.status == TimerStatus::Running {
                            timer.play_pause_timer();
                            state.status = TimerStatus::Paused;
                            let _ = update_tx.send(CoreUpdate::TimerState(state.clone()));
                        }
                    }
                    Command::Resume => {
                        if state.status == TimerStatus::Paused {
                            timer.play_pause_timer();
                            state.status = TimerStatus::Running;
                            let _ = update_tx.send(CoreUpdate::TimerState(state.clone()));
                        }
                    }
                    Command::SkipPhase => {
                        timer.end_section_early();
                        timer.start_timer();
                        state.status = TimerStatus::Running;
                        let _ = update_tx.send(CoreUpdate::TimerState(state.clone()));
                    }
                    Command::Reset => {
                        // Descarta callbacks pendentes do timer anterior.
                        while callback_rx.try_recv().is_ok() {}
                        timer = make_timer(&config);
                        state = initial_state(&config);
                        let _ = update_tx.send(CoreUpdate::TimerState(state.clone()));
                    }
                }
            }

            callback = callback_rx.recv() => {
                let Some(callback) = callback else {
                    break;
                };

                match callback {
                    Callback::Tick { remaining, phase, running } => {
                        let previous_phase = state.phase;
                        let status = if running {
                            TimerStatus::Running
                        } else if state.status == TimerStatus::Idle {
                            TimerStatus::Idle
                        } else {
                            TimerStatus::Paused
                        };

                        let next_state = TimerState {
                            phase,
                            remaining,
                            status,
                        };

                        if previous_phase != phase && status == TimerStatus::Running {
                            let _ = update_tx.send(CoreUpdate::Event(CoreEvent::SessionStarted { phase }));
                        }

                        // O Trata pode chamar o callback em intervalos menores
                        // que um segundo. A interface do timer trabalha em
                        // segundos; evita publicar snapshots idênticos para o
                        // restante da aplicação.
                        let changed = state.phase != next_state.phase
                            || state.status != next_state.status
                            || state.remaining.as_secs() != next_state.remaining.as_secs();
                        state = next_state;

                        if changed {
                            let _ = update_tx.send(CoreUpdate::TimerState(state.clone()));
                        }
                    }
                    Callback::SectionEnded(phase) => {
                        let _ = update_tx.send(CoreUpdate::Event(CoreEvent::SessionEnded { phase }));
                    }
                }
            }

            _ = pump.tick() => {
                timer.pump_timer();
            }
        }
    }

    // Remove o sender global ao encerrar o serviço para que callbacks tardios
    // não tentem enviar para uma tarefa que já não existe.
    if let Some(slot) = CALLBACK_TX.get() {
        if let Ok(mut sender) = slot.lock() {
            *sender = None;
        }
    }
}
