use super::*;
use lxst_core::{
    CodecKind, OpusDecoderState, OpusEncoderState, SyntheticSource, SyntheticSourceKind,
};
use rns_crypto::ed25519::Ed25519PrivateKey;
use rns_identity::announce::AnnounceData;
use rns_link::link::LinkState;
use rns_transport::{
    constants::InterfaceMode,
    link_messages::PacketMetrics,
    messages::{
        InterfaceRole, PathTableRpcEntry, RecalledDestinationRpcEntry, TransportMessage,
        TransportQuery, TransportQueryResponse,
    },
};

fn link(byte: u8) -> LinkId {
    [byte; 16]
}

/// Announces leave at once: by default the process stamper holds them for a
/// value-25 stamp, seconds in a debug build.
/// Reticulum 1.6.2 stamps announces and link requests and enforces both;
/// these fixtures use unstamped ones.
fn unstamped_announces() {
    rns_runtime::destination_stamper::configure(
        rns_transport::stamps::StampPolicy {
            stamp_destinations: false,
            stamps_enforced: false,
            lr_stamps_enforced: false,
            always_stamp_lrs: false,
            ..rns_runtime::destination_stamper::policy()
        },
        None,
    );
}

fn identity(byte: u8) -> IdentityHash {
    [byte; 16]
}

fn recalled_destination(
    destination_hash: [u8; 16],
    hops: u8,
    public_key: [u8; 64],
) -> RecalledDestinationRpcEntry {
    let mut entry = RecalledDestinationRpcEntry::default();
    entry.dest_hash = destination_hash;
    entry.public_key = public_key;
    entry.app_data = None;
    entry.ratchet = None;
    entry.hops = hops;
    entry.timestamp = 1234.0;
    entry
}

fn path_entry(destination_hash: [u8; 16], hops: u8) -> PathTableRpcEntry {
    let mut entry = PathTableRpcEntry::default();
    entry.hash = destination_hash;
    entry.timestamp = 1235.0;
    entry.via = None;
    entry.hops = hops;
    entry.expires = 3600.0;
    entry.value = None;
    entry.used = 0.0;
    entry.lr_cost = None;
    entry.interface = "test".to_string();
    entry.interface_id = 1;
    entry.interface_mode = InterfaceMode::Full;
    entry.interface_role = InterfaceRole::Normal;
    entry
}

fn packet(signals: impl IntoIterator<Item = Signal>) -> Vec<u8> {
    LxstPacket::signalling(signals).encode().unwrap()
}

fn synthetic_frame_for_profile(profile: Profile) -> RawAudioFrame {
    SyntheticSource::new(
        profile.channels(),
        profile.sample_rate_hz(),
        profile.sample_frames_per_packet(),
        SyntheticSourceKind::Sine {
            frequency_hz: 440.0,
            amplitude: 0.25,
        },
    )
    .unwrap()
    .next_raw_frame()
    .unwrap()
}

fn active_link_pair() -> (Link, Link) {
    let dest_hash = [0xAA; 16];
    let identity_key = Ed25519PrivateKey::generate();
    let identity_pub = identity_key.public_key();

    let (mut initiator, request_data) = Link::new_initiator(dest_hash, 1);
    let (mut responder, proof_data) =
        Link::new_responder(&request_data, &identity_key, dest_hash, 1).unwrap();

    let rtt_data = initiator
        .validate_proof(&proof_data, &identity_pub, &identity_pub.to_bytes())
        .unwrap();
    responder.receive_rtt_packet(&rtt_data).unwrap();

    (initiator, responder)
}

fn established_outgoing_service(
    profile: Profile,
    remote_identity_byte: u8,
    event_capacity: usize,
) -> (
    TelephonyService,
    Link,
    LinkId,
    mpsc::Sender<DestinationEvent>,
    mpsc::Receiver<TelephonyServiceEvent>,
) {
    let (service, receiver, link_id, link_event_tx, service_events, _transport_rx) =
        established_outgoing_service_with_transport(profile, remote_identity_byte, event_capacity);
    (service, receiver, link_id, link_event_tx, service_events)
}

fn established_outgoing_service_with_transport(
    profile: Profile,
    remote_identity_byte: u8,
    event_capacity: usize,
) -> (
    TelephonyService,
    Link,
    LinkId,
    mpsc::Sender<DestinationEvent>,
    mpsc::Receiver<TelephonyServiceEvent>,
    mpsc::Receiver<TransportMessage>,
) {
    let (sender, receiver) = active_link_pair();
    let link_id = sender.link_id;
    let local_identity = Identity::new();
    let remote_identity = identity(remote_identity_byte);

    let (transport_tx, mut transport_rx) = mpsc::channel(32);
    let mut endpoint = TelephonyRnsEndpoint::register(transport_tx, &local_identity).unwrap();
    let _listener_registration = transport_rx.try_recv().unwrap();
    let (link_event_tx, event_rx) = mpsc::channel(4);
    endpoint.outgoing_links.insert(
        link_id,
        OutgoingLinkState {
            link: sender,
            event_rx,
            endpoint: None,
        },
    );

    let mut core = TelephonyRuntimeCore::new();
    core.start_outgoing_call(link_id, remote_identity, Some(profile))
        .unwrap();
    for status in [
        SignallingStatus::Available,
        SignallingStatus::Ringing,
        SignallingStatus::Connecting,
        SignallingStatus::Established,
    ] {
        core.accept_lxst_plaintext(link_id, &packet([Signal::from(status)]))
            .unwrap();
    }

    let (_control_tx, control_rx) = mpsc::channel(1);
    let (event_tx, service_events) = mpsc::channel(event_capacity);
    (
        TelephonyService::new(endpoint, core, control_rx, event_tx),
        receiver,
        link_id,
        link_event_tx,
        service_events,
        transport_rx,
    )
}

fn ringing_incoming_service(
    transport_capacity: usize,
    event_capacity: usize,
    config: TelephonyServiceConfig,
) -> (
    TelephonyService,
    Link,
    LinkId,
    mpsc::Receiver<TransportMessage>,
    mpsc::Receiver<TelephonyServiceEvent>,
) {
    let (sender, receiver) = active_link_pair();
    let link_id = sender.link_id;
    let local_identity = Identity::new();
    let (transport_tx, transport_rx) = mpsc::channel(transport_capacity);
    let mut endpoint = TelephonyRnsEndpoint::register(transport_tx, &local_identity).unwrap();
    let (_link_event_tx, link_event_rx) = mpsc::channel(4);
    endpoint.outgoing_links.insert(
        link_id,
        OutgoingLinkState {
            link: sender,
            event_rx: link_event_rx,
            endpoint: None,
        },
    );

    let mut core = TelephonyRuntimeCore::new();
    core.incoming_link_established(link_id);
    core.caller_identified(link_id, identity(0x5A)).unwrap();

    let (_control_tx, control_rx) = mpsc::channel(4);
    let (event_tx, event_rx) = mpsc::channel(event_capacity);
    (
        TelephonyService::with_config(endpoint, core, control_rx, event_tx, config),
        receiver,
        link_id,
        transport_rx,
        event_rx,
    )
}

fn queue_inbound_opus_frame(
    link_event_tx: &mpsc::Sender<DestinationEvent>,
    receiver: &Link,
    link_id: LinkId,
    encoder: &mut OpusEncoderState,
    frame: RawAudioFrame,
) {
    let opus_frame = encoder.encode_frame(&frame).unwrap();
    let plaintext = LxstPacket::frame(opus_frame).encode().unwrap();
    let encrypted = receiver.encrypt(&plaintext).unwrap();
    link_event_tx
        .try_send(DestinationEvent::InboundPacket {
            interface_owner: None,
            raw: Bytes::from(link_data_packet(
                link_id,
                rns_wire::context::PacketContext::None,
                &encrypted,
            )),
            interface_id: 1,
            metrics: PacketMetrics::default(),
        })
        .unwrap();
}

fn take_outbound(
    rx: &mut mpsc::Receiver<TransportMessage>,
) -> (rns_wire::header::PacketHeader, Vec<u8>) {
    let outbound = loop {
        let message = rx.try_recv().unwrap();
        match message {
            TransportMessage::Outbound(outbound) => break outbound,
            TransportMessage::SendLinkRequest { request, result_tx } => {
                result_tx.send(Ok(())).unwrap();
                break request;
            }
            TransportMessage::SendLinkEndpoint {
                request: outbound,
                result_tx,
                ..
            }
            | TransportMessage::SendLinkEndpointAndUnbind {
                request: outbound,
                result_tx,
                ..
            }
            | TransportMessage::SendLinkEndpointBestEffort {
                request: outbound,
                result_tx,
                ..
            } => {
                let _ = result_tx.send(LinkEndpointSendResult::Sent);
                break outbound;
            }
            TransportMessage::BindLinkEndpoint { result_tx, .. } => {
                let _ = result_tx.send(LinkEndpointBindResult::Bound);
                continue;
            }
            other => panic!("expected outbound packet, got {other:?}"),
        }
    };
    let (header, data_offset) = rns_wire::header::PacketHeader::unpack(&outbound.raw).unwrap();
    (header, outbound.raw[data_offset..].to_vec())
}

fn collect_ready_service_events(
    rx: &mut mpsc::Receiver<TelephonyServiceEvent>,
) -> Vec<TelephonyServiceEvent> {
    let mut events = Vec::new();
    while let Ok(event) = rx.try_recv() {
        events.push(event);
    }
    events
}

fn assert_deregistered_link(rx: &mut mpsc::Receiver<TransportMessage>, link_id: LinkId) {
    let deregister_link = loop {
        let message = rx.try_recv().unwrap();
        if matches!(message, TransportMessage::UnbindLinkEndpoint { .. }) {
            continue;
        }
        break message;
    };
    let TransportMessage::DeregisterDestination {
        hash: deregistered_hash,
    } = deregister_link
    else {
        panic!("expected DeregisterDestination, got {deregister_link:?}");
    };
    assert_eq!(deregistered_hash, link_id);
}

fn assert_deregistered_destination(
    rx: &mut mpsc::Receiver<TransportMessage>,
    destination_hash: [u8; 16],
) {
    let deregister = rx.try_recv().unwrap();
    let TransportMessage::DeregisterDestination { hash } = deregister else {
        panic!("expected DeregisterDestination, got {deregister:?}");
    };
    assert_eq!(hash, destination_hash);
}

fn link_proof_packet(link_id: LinkId, proof_data: &[u8]) -> Vec<u8> {
    let header = rns_wire::header::PacketHeader {
        flags: rns_wire::flags::PacketFlags {
            header_type: rns_wire::flags::HeaderType::Header1,
            context_flag: false,
            transport_type: rns_wire::flags::TransportType::Broadcast,
            destination_type: rns_wire::flags::DestinationType::Link,
            packet_type: rns_wire::flags::PacketType::Proof,
        },
        hops: 0,
        transport_id: None,
        destination_hash: link_id,
        context: rns_wire::context::PacketContext::Lrproof,
    };
    let mut raw = header.pack();
    raw.extend_from_slice(proof_data);
    raw
}

fn link_data_packet(
    link_id: LinkId,
    context: rns_wire::context::PacketContext,
    body: &[u8],
) -> Vec<u8> {
    let header = rns_wire::header::PacketHeader {
        flags: rns_wire::flags::PacketFlags {
            header_type: rns_wire::flags::HeaderType::Header1,
            context_flag: false,
            transport_type: rns_wire::flags::TransportType::Broadcast,
            destination_type: rns_wire::flags::DestinationType::Link,
            packet_type: rns_wire::flags::PacketType::Data,
        },
        hops: 0,
        transport_id: None,
        destination_hash: link_id,
        context,
    };
    let mut raw = header.pack();
    raw.extend_from_slice(body);
    raw
}

#[test]
fn telephony_destination_uses_full_lxst_name() {
    let identity = Identity::new();
    let destination = telephony_inbound_destination(&identity).unwrap();

    assert_eq!(destination.app_name, TELEPHONY_DESTINATION_NAME);
    assert_eq!(destination.hash, telephony_destination_hash(&identity.hash));
    assert_eq!(destination.proof_strategy, ProofStrategy::ProveNone);
}

#[test]
fn caller_access_policy_matches_python_allow_and_block_order() {
    let allowed = identity(0x11);
    let blocked = identity(0x22);
    let policy = CallerAccessPolicy {
        allowed: CallerAllowPolicy::List(vec![allowed, blocked]),
        blocked: vec![blocked],
    };

    assert!(policy.is_allowed(&allowed));
    assert!(!policy.is_allowed(&blocked));
    assert!(!policy.is_allowed(&identity(0x33)));
    assert!(
        !CallerAccessPolicy {
            allowed: CallerAllowPolicy::None,
            blocked: Vec::new(),
        }
        .is_allowed(&allowed)
    );
}

#[test]
fn incoming_call_identify_answer_and_hangup_emit_python_ordered_commands() {
    let mut core = TelephonyRuntimeCore::new();
    let link_id = link(0xAA);
    let remote = identity(0x10);

    assert_eq!(
        core.incoming_link_established(link_id),
        vec![TelephonyCommand::SendSignal {
            link_id,
            signal: Signal::from(SignallingStatus::Available),
        }]
    );
    assert_eq!(core.pending_link_count(), 1);

    assert_eq!(
        core.caller_identified(link_id, remote).unwrap(),
        vec![
            TelephonyCommand::ResetDialingPipelines { link_id },
            TelephonyCommand::SendSignal {
                link_id,
                signal: Signal::from(SignallingStatus::Ringing),
            },
            TelephonyCommand::RingIncomingCall {
                link_id,
                remote_identity: remote,
            },
        ]
    );
    assert_eq!(core.pending_link_count(), 0);
    assert_eq!(
        core.active_call().unwrap().call.status(),
        SignallingStatus::Ringing
    );

    assert_eq!(
        core.answer_active(link_id).unwrap(),
        vec![
            TelephonyCommand::SelectProfile {
                link_id,
                profile: Profile::DEFAULT,
            },
            TelephonyCommand::SelectMode {
                link_id,
                mode: CallMode::FullDuplex,
            },
            TelephonyCommand::SendSignal {
                link_id,
                signal: Signal::from(SignallingStatus::Connecting),
            },
            TelephonyCommand::OpenAudioPipelines { link_id },
            TelephonyCommand::SendSignal {
                link_id,
                signal: Signal::from(SignallingStatus::Established),
            },
            TelephonyCommand::StartAudioPipelines { link_id },
        ]
    );
    assert_eq!(
        core.active_call().unwrap().call.status(),
        SignallingStatus::Established
    );

    assert_eq!(
        core.accept_lxst_plaintext(
            link_id,
            &packet([Signal::from(SignallingStatus::Established)]),
        )
        .unwrap()
        .commands,
        vec![TelephonyCommand::IgnoredSignal {
            link_id,
            signal: Signal::from(SignallingStatus::Established),
        }]
    );
    assert_eq!(
        core.active_call().unwrap().call.status(),
        SignallingStatus::Established
    );

    assert_eq!(
        core.hangup_active(false).unwrap(),
        vec![
            TelephonyCommand::TeardownLink { link_id },
            TelephonyCommand::StopAudioPipelines { link_id },
            TelephonyCommand::CallTerminated {
                link_id,
                reason: None,
            },
        ]
    );
    assert!(core.active_call().is_none());
}

#[test]
fn an_exact_hangup_ends_only_the_call_it_names() {
    let mut core = TelephonyRuntimeCore::new();
    let link_id = link(0xA5);
    assert!(matches!(
        core.hangup_exact(link_id, false),
        Err(Error::NoActiveCall)
    ));
    core.incoming_link_established(link_id);
    core.caller_identified(link_id, identity(0xA6)).unwrap();

    assert!(matches!(
        core.hangup_exact(link(0xFF), false),
        Err(Error::WrongActiveLink)
    ));
    assert_eq!(
        core.active_call().unwrap().call.status(),
        SignallingStatus::Ringing
    );

    let commands = core.hangup_exact(link_id, false).unwrap();
    assert!(commands.contains(&TelephonyCommand::CallTerminated {
        link_id,
        reason: None
    }));
    assert!(core.active_call().is_none());
}

#[test]
fn answer_admission_is_scoped_to_the_exact_ringing_incoming_link() {
    let mut core = TelephonyRuntimeCore::new();
    let link_id = link(0xA1);
    core.incoming_link_established(link_id);
    core.caller_identified(link_id, identity(0xA2)).unwrap();

    assert!(matches!(
        core.answer_active(link(0xFF)),
        Err(Error::WrongActiveLink)
    ));
    let active = core.active_call().unwrap();
    assert_eq!(active.call.status(), SignallingStatus::Ringing);
    assert!(!active.call.answered());

    core.answer_active(link_id).unwrap();
    assert!(matches!(
        core.answer_active(link_id),
        Err(Error::CallNotAnswerable)
    ));
    assert_eq!(
        core.active_call().unwrap().call.status(),
        SignallingStatus::Established
    );
}

#[tokio::test]
async fn answer_control_acks_authoritative_connecting_after_atomic_admission() {
    let (mut service, receiver, link_id, mut transport_rx, mut event_rx) =
        ringing_incoming_service(8, 8, TelephonyServiceConfig::default());
    let _destination_registration = transport_rx.try_recv().unwrap();
    let (reply, result) = oneshot::channel();

    assert!(
        service
            .handle_control(TelephonyControl::Answer {
                expected_link_id: link_id,
                reply,
            })
            .await
    );
    let snapshot = result.await.unwrap().unwrap();
    assert_eq!(snapshot.link_id, link_id);
    assert_eq!(snapshot.role, CallRole::Incoming);
    assert_eq!(snapshot.status, SignallingStatus::Established);
    assert!(snapshot.answered);

    let mut signals = Vec::new();
    for _ in 0..2 {
        let (_header, encrypted) = take_outbound(&mut transport_rx);
        signals.extend(
            LxstPacket::decode(&receiver.decrypt(&encrypted).unwrap())
                .unwrap()
                .signals,
        );
    }
    assert_eq!(
        signals,
        vec![
            Signal::from(SignallingStatus::Connecting),
            Signal::from(SignallingStatus::Established),
        ]
    );

    let events = collect_ready_service_events(&mut event_rx);
    assert!(matches!(
        events.last(),
        Some(TelephonyServiceEvent::Snapshot(snapshot))
            if snapshot.active_call.as_ref().is_some_and(|active| {
                active.link_id == link_id
                    && active.status == SignallingStatus::Established
                    && active.answered
            })
    ));
}

#[tokio::test]
async fn answered_callee_is_established_and_ignores_the_caller_echo() {
    let (mut service, _receiver, link_id, mut transport_rx, mut event_rx) =
        ringing_incoming_service(8, 12, TelephonyServiceConfig::default());
    let _destination_registration = transport_rx.try_recv().unwrap();
    let answer = service.answer_exact(link_id).await.unwrap();
    assert_eq!(answer.status, SignallingStatus::Established);
    let events = collect_ready_service_events(&mut event_rx);
    assert!(events.iter().any(|event| matches!(
        event,
        TelephonyServiceEvent::Drive(TelephonyDriveStep { step, .. })
            if step.commands.contains(&TelephonyCommand::StartAudioPipelines { link_id })
    )));

    let step = service
        .core
        .accept_lxst_plaintext(
            link_id,
            &packet([Signal::from(SignallingStatus::Established)]),
        )
        .unwrap();
    assert_eq!(
        step.commands,
        vec![TelephonyCommand::IgnoredSignal {
            link_id,
            signal: Signal::from(SignallingStatus::Established),
        }]
    );
    assert_eq!(
        service.core.snapshot().active_call.unwrap().status,
        SignallingStatus::Established
    );
}

#[tokio::test]
async fn answer_transport_backpressure_rolls_back_without_publishing_a_prefix() {
    let (mut service, _receiver, link_id, mut transport_rx, _event_rx) =
        ringing_incoming_service(1, 8, TelephonyServiceConfig::default());

    assert!(matches!(
        service.answer_exact(link_id).await,
        Err(Error::TransportFull)
    ));
    let active = service.core.active_call().unwrap();
    assert_eq!(active.call.status(), SignallingStatus::Ringing);
    assert!(!active.call.answered());

    assert!(matches!(
        transport_rx.try_recv().unwrap(),
        TransportMessage::RegisterDestination { .. }
    ));
    assert!(transport_rx.try_recv().is_err());
}

#[tokio::test(start_paused = true)]
async fn answered_callee_sends_one_answer_and_never_times_out_waiting_for_echo() {
    let (mut service, _receiver, link_id, mut transport_rx, mut event_rx) =
        ringing_incoming_service(16, 64, TelephonyServiceConfig::default());
    let _destination_registration = transport_rx.try_recv().unwrap();
    service.answer_exact(link_id).await.unwrap();
    let _ = take_outbound(&mut transport_rx);
    let _ = take_outbound(&mut transport_rx);
    let _ = collect_ready_service_events(&mut event_rx);

    for _ in 0..100 {
        tokio::time::advance(Duration::from_millis(100)).await;
        assert!(service.handle_due_timeout().await);
    }
    while let Ok(message) = transport_rx.try_recv() {
        assert!(
            !matches!(
                message,
                TransportMessage::Outbound(_)
                    | TransportMessage::SendLinkEndpoint { .. }
                    | TransportMessage::SendLinkEndpointBestEffort { .. }
            ),
            "no answer retry is sent: {message:?}"
        );
    }
    let events = collect_ready_service_events(&mut event_rx);
    let active = service
        .core
        .active_call()
        .unwrap_or_else(|| panic!("{events:?}"));
    assert_eq!(active.call.status(), SignallingStatus::Established);
    assert!(
        !events
            .iter()
            .any(|event| matches!(event, TelephonyServiceEvent::CallTerminated { .. }))
    );
}

#[test]
fn blocked_or_busy_incoming_call_sends_busy_and_tears_down() {
    let blocked = identity(0x44);
    let mut core = TelephonyRuntimeCore::with_access_policy(CallerAccessPolicy {
        allowed: CallerAllowPolicy::All,
        blocked: vec![blocked],
    });
    let link_id = link(0xBB);

    core.incoming_link_established(link_id);
    assert_eq!(
        core.caller_identified(link_id, blocked).unwrap(),
        vec![
            TelephonyCommand::SendSignal {
                link_id,
                signal: Signal::from(SignallingStatus::Busy),
            },
            TelephonyCommand::TeardownLink { link_id },
        ]
    );
    assert!(core.active_call().is_none());

    core.start_outgoing_call(link(0xCC), identity(0x55), None)
        .unwrap();
    assert_eq!(
        core.incoming_link_established(link(0xDD)),
        vec![
            TelephonyCommand::SendSignal {
                link_id: link(0xDD),
                signal: Signal::from(SignallingStatus::Busy),
            },
            TelephonyCommand::TeardownLink {
                link_id: link(0xDD)
            },
        ]
    );
}

/// An answered incoming call from `remote` on `link_id`.
fn established_incoming(core: &mut TelephonyRuntimeCore, link_id: LinkId, remote: IdentityHash) {
    core.incoming_link_established(link_id);
    core.caller_identified(link_id, remote).unwrap();
    core.answer_active(link_id).unwrap();
}

/// Twenty silent Opus frames, as a muted Python peer still sends.
fn muted_frames(core: &mut TelephonyRuntimeCore, link_id: LinkId) {
    let profile = Profile::DEFAULT;
    let mut encoder = OpusEncoderState::new(profile).unwrap();
    let silence = RawAudioFrame::new(
        profile.channels(),
        vec![0.0; profile.sample_frames_per_packet() * usize::from(profile.channels())],
    )
    .unwrap();
    let frame = encoder.encode_frame(&silence).unwrap();
    core.accept_lxst_plaintext(link_id, &LxstPacket::frame(frame).encode().unwrap())
        .unwrap();
}

fn busy_and_teardown(link_id: LinkId) -> Vec<TelephonyCommand> {
    vec![
        TelephonyCommand::SendSignal {
            link_id,
            signal: Signal::from(SignallingStatus::Busy),
        },
        TelephonyCommand::TeardownLink { link_id },
    ]
}

#[tokio::test(start_paused = true)]
async fn the_same_caller_replaces_a_call_that_has_gone_silent() {
    let mut core = TelephonyRuntimeCore::new();
    let (old, new, remote) = (link(0x51), link(0x52), identity(0x50));
    established_incoming(&mut core, old, remote);
    muted_frames(&mut core, old);
    tokio::time::advance(TELEPHONY_SILENT_CALL_REPLACE_AFTER).await;

    assert_eq!(
        core.incoming_link_established(new),
        vec![TelephonyCommand::SendSignal {
            link_id: new,
            signal: Signal::from(SignallingStatus::Available),
        }]
    );
    assert_eq!(
        core.caller_identified(new, remote).unwrap(),
        vec![
            TelephonyCommand::TeardownLink { link_id: old },
            TelephonyCommand::StopAudioPipelines { link_id: old },
            TelephonyCommand::CallTerminated {
                link_id: old,
                reason: None,
            },
            TelephonyCommand::ResetDialingPipelines { link_id: new },
            TelephonyCommand::SendSignal {
                link_id: new,
                signal: Signal::from(SignallingStatus::Ringing),
            },
            TelephonyCommand::RingIncomingCall {
                link_id: new,
                remote_identity: remote,
            },
        ]
    );
    let active = core.active_call().unwrap();
    assert_eq!(active.link_id, new);
    assert_eq!(active.call.status(), SignallingStatus::Ringing);
    assert!(
        core.link_closed(old).is_empty(),
        "the old link's close ends nothing"
    );
}

#[tokio::test(start_paused = true)]
async fn a_call_still_receiving_keeps_the_line_busy_for_its_own_caller() {
    let mut core = TelephonyRuntimeCore::new();
    let (old, new, remote) = (link(0x61), link(0x62), identity(0x60));
    established_incoming(&mut core, old, remote);
    for _ in 0..10 {
        tokio::time::advance(Duration::from_secs(1)).await;
        muted_frames(&mut core, old);
    }

    assert_eq!(core.incoming_link_established(new), busy_and_teardown(new));
    assert_eq!(core.pending_link_count(), 0);
    assert_eq!(core.active_call().unwrap().link_id, old);

    // Admitted while silent, refused once frames arrive again before identify.
    tokio::time::advance(TELEPHONY_SILENT_CALL_REPLACE_AFTER).await;
    core.incoming_link_established(new);
    muted_frames(&mut core, old);
    assert_eq!(
        core.caller_identified(new, remote).unwrap(),
        busy_and_teardown(new)
    );
    assert_eq!(core.active_call().unwrap().link_id, old);
}

#[tokio::test(start_paused = true)]
async fn a_silent_call_keeps_the_line_busy_for_anyone_else() {
    let mut core = TelephonyRuntimeCore::new();
    let (old, new, remote) = (link(0x71), link(0x72), identity(0x70));
    established_incoming(&mut core, old, remote);
    tokio::time::advance(TELEPHONY_SILENT_CALL_REPLACE_AFTER).await;

    core.incoming_link_established(new);
    assert_eq!(
        core.caller_identified(new, identity(0x7F)).unwrap(),
        busy_and_teardown(new)
    );
    // Nor for its own caller once blocked.
    core.set_access_policy(CallerAccessPolicy {
        allowed: CallerAllowPolicy::All,
        blocked: vec![remote],
    });
    core.incoming_link_established(new);
    assert_eq!(
        core.caller_identified(new, remote).unwrap(),
        busy_and_teardown(new)
    );
    assert_eq!(core.active_call().unwrap().link_id, old);
    assert_eq!(
        core.active_call().unwrap().call.status(),
        SignallingStatus::Established
    );
}

#[tokio::test(start_paused = true)]
async fn only_an_established_call_gives_way_to_its_caller() {
    let mut core = TelephonyRuntimeCore::new();
    let (ringing, new, remote) = (link(0x81), link(0x82), identity(0x80));
    core.incoming_link_established(ringing);
    core.caller_identified(ringing, remote).unwrap();
    tokio::time::advance(TELEPHONY_SILENT_CALL_REPLACE_AFTER).await;
    assert_eq!(core.incoming_link_established(new), busy_and_teardown(new));

    let mut core = TelephonyRuntimeCore::new();
    established_incoming(&mut core, ringing, remote);
    core.set_external_busy(true);
    tokio::time::advance(TELEPHONY_SILENT_CALL_REPLACE_AFTER).await;
    assert_eq!(core.incoming_link_established(new), busy_and_teardown(new));
}

#[tokio::test]
async fn link_timing_control_reports_the_call_links_rtt_and_keepalive() {
    let (mut service, _receiver, link_id, _link_event_tx, _events) =
        established_outgoing_service(Profile::DEFAULT, 0x90, 4);
    let caller_link = &service.endpoint.outgoing_links[&link_id].link;
    let rtt = caller_link.rtt.expect("the proof measured a round trip");
    let keepalive = caller_link.keepalive.keepalive_interval;
    // Link.py: the RTT scaled to KEEPALIVE_MAX at KEEPALIVE_MAX_RTT, within its floor and cap.
    use rns_link::constants::{KEEPALIVE_MAX, KEEPALIVE_MAX_RTT, KEEPALIVE_MIN};
    let expected = (rtt.as_secs_f64() * (KEEPALIVE_MAX / KEEPALIVE_MAX_RTT))
        .clamp(KEEPALIVE_MIN, KEEPALIVE_MAX);
    assert!(
        (keepalive.as_secs_f64() - expected).abs() < 1e-6,
        "{keepalive:?} for a {rtt:?} round trip"
    );

    for (queried, expected) in [
        (link_id, Some(LinkTiming { rtt, keepalive })),
        (link(0xEE), None),
    ] {
        let (reply, answer) = oneshot::channel();
        assert!(
            service
                .handle_control(TelephonyControl::QueryLinkTiming {
                    link_id: queried,
                    reply,
                })
                .await
        );
        assert_eq!(answer.await.unwrap(), expected);
    }
}

#[test]
fn outgoing_signalling_from_lxst_packets_drives_call_setup() {
    let mut core = TelephonyRuntimeCore::new();
    let link_id = link(0xCC);
    core.start_outgoing_call(link_id, identity(0x77), Some(Profile::LatencyLow))
        .unwrap();

    let available = core
        .accept_lxst_plaintext(
            link_id,
            &packet([Signal::from(SignallingStatus::Available)]),
        )
        .unwrap();
    assert_eq!(
        available.commands,
        vec![TelephonyCommand::IdentifyLocalIdentity { link_id }]
    );

    let ringing = core
        .accept_lxst_plaintext(link_id, &packet([Signal::from(SignallingStatus::Ringing)]))
        .unwrap();
    assert_eq!(
        ringing.commands,
        vec![
            TelephonyCommand::SelectProfile {
                link_id,
                profile: Profile::LatencyLow,
            },
            TelephonyCommand::SelectMode {
                link_id,
                mode: CallMode::FullDuplex,
            },
            TelephonyCommand::PrepareDialingPipelines { link_id },
            TelephonyCommand::SendSignalPair {
                link_id,
                signals: [
                    Signal::from(Profile::LatencyLow),
                    Signal::from(CallMode::FullDuplex)
                ],
            },
            TelephonyCommand::StartDialTone { link_id },
        ]
    );

    let connecting = core
        .accept_lxst_plaintext(
            link_id,
            &packet([Signal::from(SignallingStatus::Connecting)]),
        )
        .unwrap();
    assert_eq!(
        connecting.commands,
        vec![
            TelephonyCommand::ResetDialingPipelines { link_id },
            TelephonyCommand::OpenAudioPipelines { link_id },
            TelephonyCommand::SendSignal {
                link_id,
                signal: Signal::from(SignallingStatus::Established),
            },
        ]
    );

    let established = core
        .accept_lxst_plaintext(
            link_id,
            &packet([Signal::from(SignallingStatus::Established)]),
        )
        .unwrap();
    assert_eq!(
        established.commands,
        vec![TelephonyCommand::StartAudioPipelines { link_id }]
    );
    assert_eq!(
        core.active_call().unwrap().call.status(),
        SignallingStatus::Established
    );
}

#[test]
fn local_profile_switch_updates_active_call_and_signals_remote() {
    let mut core = TelephonyRuntimeCore::new();
    let link_id = link(0xC7);
    core.start_outgoing_call(link_id, identity(0xC8), Some(Profile::QualityMedium))
        .unwrap();
    core.receive_signal(link_id, Signal::from(SignallingStatus::Established))
        .unwrap();

    assert_eq!(
        core.switch_active_profile(Profile::QualityHigh).unwrap(),
        vec![
            TelephonyCommand::SendSignal {
                link_id,
                signal: Signal::from(Profile::QualityHigh),
            },
            TelephonyCommand::SwitchProfile {
                link_id,
                profile: Profile::QualityHigh,
            },
        ]
    );
    assert_eq!(
        core.active_call().unwrap().call.profile(),
        Some(Profile::QualityHigh)
    );
    assert!(
        core.switch_active_profile(Profile::QualityHigh)
            .unwrap()
            .is_empty()
    );
}

#[test]
fn incoming_call_ignores_status_signalling_until_answered() {
    let mut core = TelephonyRuntimeCore::new();
    let link_id = link(0xEE);

    core.incoming_link_established(link_id);
    core.caller_identified(link_id, identity(0x88)).unwrap();

    let step = core
        .accept_lxst_plaintext(
            link_id,
            &packet([Signal::from(SignallingStatus::Established)]),
        )
        .unwrap();
    assert_eq!(
        step.commands,
        vec![TelephonyCommand::IgnoredSignal {
            link_id,
            signal: Signal::from(SignallingStatus::Established),
        }]
    );
    assert_eq!(
        core.active_call().unwrap().call.status(),
        SignallingStatus::Ringing
    );
}

#[test]
fn remote_busy_terminates_and_clears_active_call() {
    let mut core = TelephonyRuntimeCore::new();
    let link_id = link(0xAB);
    core.start_outgoing_call(link_id, identity(0x99), None)
        .unwrap();

    assert_eq!(
        core.receive_signal(link_id, Signal::from(SignallingStatus::Busy))
            .unwrap(),
        vec![
            TelephonyCommand::StopAudioPipelines { link_id },
            TelephonyCommand::TeardownLink { link_id },
            TelephonyCommand::CallTerminated {
                link_id,
                reason: Some(SignallingStatus::Busy),
            },
        ]
    );
    assert!(core.active_call().is_none());
    assert!(matches!(
        core.receive_signal(link_id, Signal::from(SignallingStatus::Available)),
        Err(Error::NoActiveCall)
    ));
}

#[test]
fn link_closed_stops_active_call_and_forgets_pending_links() {
    let mut core = TelephonyRuntimeCore::new();
    let pending = link(0x01);
    core.incoming_link_established(pending);
    assert!(core.link_closed(pending).is_empty());
    assert_eq!(core.pending_link_count(), 0);

    let active = link(0x02);
    core.start_outgoing_call(active, identity(0x02), None)
        .unwrap();
    assert_eq!(
        core.link_closed(active),
        vec![
            TelephonyCommand::StopAudioPipelines { link_id: active },
            TelephonyCommand::CallTerminated {
                link_id: active,
                reason: None,
            },
        ]
    );
    assert!(core.active_call().is_none());
}

#[test]
fn runtime_snapshot_reports_busy_pending_and_active_call_state() {
    let mut core = TelephonyRuntimeCore::new();
    let pending = link(0xA1);
    core.set_external_busy(true);
    core.incoming_link_established(pending);

    assert_eq!(
        core.snapshot(),
        TelephonyRuntimeSnapshot {
            external_busy: true,
            pending_link_count: 0,
            active_call: None,
        }
    );

    core.set_external_busy(false);
    core.incoming_link_established(pending);
    core.caller_identified(pending, identity(0xA2)).unwrap();
    assert_eq!(
        core.snapshot(),
        TelephonyRuntimeSnapshot {
            external_busy: false,
            pending_link_count: 0,
            active_call: Some(ActiveCallSnapshot {
                link_id: pending,
                remote_identity: identity(0xA2),
                role: CallRole::Incoming,
                status: SignallingStatus::Ringing,
                profile: None,
                mode: None,
                answered: false,
                transmit_squelched: false,
            }),
        }
    );
}

#[test]
fn signalling_packet_helper_packs_single_signal() {
    let encoded = signalling_packet(Signal::from(SignallingStatus::Available))
        .encode()
        .unwrap();
    assert_eq!(
        LxstPacket::decode(&encoded).unwrap().signals,
        vec![Signal::from(SignallingStatus::Available)]
    );
}

#[test]
fn send_signal_commands_convert_back_to_lxst_packets() {
    let link_id = link(0xB1);
    let commands = vec![
        TelephonyCommand::ResetDialingPipelines { link_id },
        TelephonyCommand::SendSignal {
            link_id,
            signal: Signal::from(SignallingStatus::Ringing),
        },
        TelephonyCommand::SendSignal {
            link_id,
            signal: Signal::from(Profile::LatencyUltraLow),
        },
        TelephonyCommand::StartDialTone { link_id },
    ];

    let packets = signalling_packets_from_commands(&commands);
    assert_eq!(packets.len(), 2);
    assert_eq!(packets[0].0, link_id);
    assert_eq!(
        packets[0].1.signals,
        vec![Signal::from(SignallingStatus::Ringing)]
    );
    assert_eq!(
        packets[1].1.signals,
        vec![Signal::from(Profile::LatencyUltraLow)]
    );
}

#[test]
fn service_events_report_incoming_calls_and_terminations() {
    let link_id = link(0xB3);
    let remote_identity = identity(0xB4);
    assert_eq!(
        service_events_from_commands(&[
            TelephonyCommand::RingIncomingCall {
                link_id,
                remote_identity,
            },
            TelephonyCommand::CallTerminated {
                link_id,
                reason: Some(SignallingStatus::Rejected),
            },
            TelephonyCommand::StopAudioPipelines { link_id },
        ]),
        vec![
            TelephonyServiceEvent::IncomingCall {
                link_id,
                remote_identity,
            },
            TelephonyServiceEvent::CallTerminated {
                link_id,
                reason: Some(SignallingStatus::Rejected),
            },
        ]
    );
}

#[test]
fn link_event_adapter_feeds_runtime_core() {
    let mut core = TelephonyRuntimeCore::new();
    let link_id = link(0xF1);
    let remote = identity(0xF2);

    assert_eq!(
        core.accept_link_event(TelephonyLinkEvent::IncomingLinkEstablished { link_id })
            .unwrap()
            .commands,
        vec![TelephonyCommand::SendSignal {
            link_id,
            signal: Signal::from(SignallingStatus::Available),
        }]
    );

    assert_eq!(
        core.accept_link_event(TelephonyLinkEvent::RemoteIdentified {
            link_id,
            remote_identity: remote,
        })
        .unwrap()
        .commands,
        vec![
            TelephonyCommand::ResetDialingPipelines { link_id },
            TelephonyCommand::SendSignal {
                link_id,
                signal: Signal::from(SignallingStatus::Ringing),
            },
            TelephonyCommand::RingIncomingCall {
                link_id,
                remote_identity: remote,
            },
        ]
    );

    assert_eq!(
        core.accept_link_event(TelephonyLinkEvent::LinkClosed { link_id })
            .unwrap()
            .commands,
        vec![
            TelephonyCommand::StopAudioPipelines { link_id },
            TelephonyCommand::CallTerminated {
                link_id,
                reason: None,
            },
        ]
    );
}

#[test]
fn generic_link_established_event_uses_current_call_role() {
    let mut core = TelephonyRuntimeCore::new();
    let outgoing_link = link(0xC1);
    core.start_outgoing_call(outgoing_link, identity(0xC2), None)
        .unwrap();

    assert_eq!(
        core.accept_link_event(TelephonyLinkEvent::LinkEstablished {
            link_id: outgoing_link,
        })
        .unwrap()
        .commands,
        Vec::new(),
    );

    let incoming_link = link(0xC3);
    assert_eq!(
        core.accept_link_event(TelephonyLinkEvent::LinkEstablished {
            link_id: incoming_link,
        })
        .unwrap()
        .commands,
        vec![
            TelephonyCommand::SendSignal {
                link_id: incoming_link,
                signal: Signal::from(SignallingStatus::Busy),
            },
            TelephonyCommand::TeardownLink {
                link_id: incoming_link,
            },
        ]
    );
}

#[test]
fn rns_endpoint_registers_lxst_telephony_destination_and_channels() {
    let identity = Identity::new();
    let (transport_tx, mut transport_rx) = mpsc::channel(1);
    let mut endpoint = TelephonyRnsEndpoint::register(transport_tx, &identity).unwrap();

    assert_eq!(
        endpoint.destination_hash,
        telephony_destination_hash(&identity.hash)
    );
    assert!(endpoint.link_established_rx.try_recv().is_err());
    assert!(endpoint.link_identified_rx.try_recv().is_err());
    assert!(endpoint.link_packet_rx.try_recv().is_err());
    assert!(endpoint.link_closed_rx.try_recv().is_err());

    let registered = transport_rx.try_recv().unwrap();
    let TransportMessage::RegisterDestination {
        hash,
        app_name,
        delivery_tx: Some(_),
    } = registered
    else {
        panic!("expected RegisterDestination, got {registered:?}");
    };

    assert_eq!(hash, endpoint.destination_hash);
    assert_eq!(app_name, TELEPHONY_DESTINATION_NAME);
}

#[test]
fn rns_endpoint_try_step_feeds_established_and_packet_events() {
    let local_identity = Identity::new();
    let (transport_tx, mut transport_rx) = mpsc::channel(1);
    let mut endpoint = TelephonyRnsEndpoint::register(transport_tx, &local_identity).unwrap();
    let _registered = transport_rx.try_recv().unwrap();

    let (established_tx, established_rx) = mpsc::channel(1);
    endpoint
        .manager
        .set_link_established_channel(established_tx.clone());
    endpoint.link_established_rx = established_rx;

    let link_id = link(0xD1);
    established_tx.try_send(link_id).unwrap();
    let mut core = TelephonyRuntimeCore::new();
    assert_eq!(
        endpoint.try_step(&mut core).unwrap().unwrap().commands,
        vec![TelephonyCommand::SendSignal {
            link_id,
            signal: Signal::from(SignallingStatus::Available),
        }]
    );

    let (packet_tx, packet_rx) = mpsc::unbounded_channel();
    endpoint
        .manager
        .set_link_packet_channel(packet_tx.clone())
        .unwrap();
    endpoint.link_packet_rx = packet_rx;
    let remote = identity(0xD2);
    core.caller_identified(link_id, remote).unwrap();
    packet_tx
        .send((
            signalling_packet(Signal::from(Profile::LatencyLow))
                .encode()
                .unwrap(),
            link_id,
        ))
        .unwrap();

    assert_eq!(
        endpoint.try_step(&mut core).unwrap().unwrap().commands,
        vec![TelephonyCommand::SelectProfile {
            link_id,
            profile: Profile::LatencyLow,
        }]
    );

    let (closed_tx, closed_rx) = mpsc::channel(1);
    endpoint.manager.set_link_closed_channel(closed_tx.clone());
    endpoint.link_closed_rx = closed_rx;
    closed_tx.try_send(link_id).unwrap();
    assert_eq!(
        endpoint.try_step(&mut core).unwrap().unwrap().commands,
        vec![
            TelephonyCommand::StopAudioPipelines { link_id },
            TelephonyCommand::CallTerminated {
                link_id,
                reason: None,
            }
        ]
    );
}

#[test]
fn rns_endpoint_try_drive_once_executes_step_commands() {
    let local_identity = Identity::new();
    let (transport_tx, mut transport_rx) = mpsc::channel(1);
    let mut endpoint = TelephonyRnsEndpoint::register(transport_tx, &local_identity).unwrap();
    let _registered = transport_rx.try_recv().unwrap();

    let link_id = link(0xE1);
    let mut core = TelephonyRuntimeCore::new();
    core.start_outgoing_call(link_id, identity(0xE2), None)
        .unwrap();

    let (packet_tx, packet_rx) = mpsc::unbounded_channel();
    endpoint
        .manager
        .set_link_packet_channel(packet_tx.clone())
        .unwrap();
    endpoint.link_packet_rx = packet_rx;
    packet_tx
        .send((
            signalling_packet(Signal::from(Profile::LatencyLow))
                .encode()
                .unwrap(),
            link_id,
        ))
        .unwrap();

    let driven = endpoint.try_drive_once(&mut core).unwrap().unwrap();
    assert_eq!(
        driven.step.commands,
        vec![TelephonyCommand::SelectProfile {
            link_id,
            profile: Profile::LatencyLow,
        }]
    );
    assert_eq!(driven.effects, vec![TelephonyCommandEffect::Noop]);
}

#[test]
fn rns_endpoint_try_drive_ready_pumps_reticulum_handshake_events() {
    unstamped_announces();
    let local_identity = Identity::new();
    let (transport_tx, mut transport_rx) = mpsc::channel(16);
    let mut endpoint = TelephonyRnsEndpoint::register(transport_tx, &local_identity).unwrap();

    let registered = transport_rx.try_recv().unwrap();
    let TransportMessage::RegisterDestination {
        delivery_tx: Some(destination_tx),
        ..
    } = registered
    else {
        panic!("expected RegisterDestination, got {registered:?}");
    };

    let (mut initiator, request_data) = Link::new_initiator(endpoint.destination_hash, 1);
    let link_id = initiator.link_id;
    destination_tx
        .try_send(DestinationEvent::LinkRequest {
            interface_owner: None,
            raw: build_link_request_packet(endpoint.destination_hash, &request_data),
            interface_id: 7,
            metrics: PacketMetrics::default(),
        })
        .unwrap();

    let mut core = TelephonyRuntimeCore::new();
    assert!(endpoint.try_drive_ready(&mut core).unwrap().is_empty());

    let bind = transport_rx.try_recv().unwrap();
    let TransportMessage::BindLinkEndpoint {
        binding,
        lifecycle_tx: responder_lifecycle_tx,
        result_tx,
    } = bind
    else {
        panic!("expected responder endpoint binding, got {bind:?}");
    };
    assert_eq!(binding.link_id, link_id);
    assert_eq!(binding.interface_id, 7);
    assert_eq!(binding.role, LinkEndpointRole::Responder);
    result_tx.send(LinkEndpointBindResult::Bound).unwrap();
    let _responder_lifecycle_tx = responder_lifecycle_tx;
    assert!(endpoint.try_drive_ready(&mut core).unwrap().is_empty());

    let register_link = transport_rx.try_recv().unwrap();
    let TransportMessage::RegisterLink {
        link_id: registered_link_id,
        destination_hash: registered_destination_hash,
        interface_id,
        initiator: registered_initiator,
        ..
    } = register_link
    else {
        panic!("expected RegisterLink, got {register_link:?}");
    };
    assert_eq!(registered_link_id, link_id);
    assert_eq!(registered_destination_hash, endpoint.destination_hash);
    assert_eq!(interface_id, 7);
    assert!(!registered_initiator);

    let proof = transport_rx.try_recv().unwrap();
    let TransportMessage::OutboundAttached {
        request: proof,
        interface_id: proof_interface_id,
    } = proof
    else {
        panic!("expected attached Link proof, got {proof:?}");
    };
    assert_eq!(proof_interface_id, 7);
    let (proof_header, proof_offset) = rns_wire::header::PacketHeader::unpack(&proof.raw).unwrap();
    let proof_data = proof.raw[proof_offset..].to_vec();
    assert_eq!(proof_header.destination_hash, link_id);
    assert_eq!(
        proof_header.flags.packet_type,
        rns_wire::flags::PacketType::Proof
    );

    let local_public_key = local_identity.get_public_key();
    let mut local_ed25519_public_key = [0u8; 32];
    local_ed25519_public_key.copy_from_slice(&local_public_key[32..64]);
    let verify_key = Ed25519PublicKey::from_bytes(&local_ed25519_public_key).unwrap();
    let rtt_data = initiator
        .validate_proof(&proof_data, &verify_key, &local_ed25519_public_key)
        .unwrap();

    destination_tx
        .try_send(DestinationEvent::InboundPacket {
            interface_owner: None,
            raw: Bytes::from(link_data_packet(
                link_id,
                rns_wire::context::PacketContext::Lrrtt,
                &rtt_data,
            )),
            interface_id: 7,
            metrics: PacketMetrics::default(),
        })
        .unwrap();

    let driven = endpoint.try_drive_ready(&mut core).unwrap();
    assert_eq!(driven.len(), 1);
    assert_eq!(
        driven[0].step.commands,
        vec![TelephonyCommand::SendSignal {
            link_id,
            signal: Signal::from(SignallingStatus::Available),
        }]
    );
    assert_eq!(
        driven[0].effects,
        vec![TelephonyCommandEffect::QueuedLinkPacket {
            link_id,
            kind: QueuedLinkPacketKind::LxstData,
        }]
    );

    let (available_header, available_data) = take_outbound(&mut transport_rx);
    assert_eq!(available_header.destination_hash, link_id);
    let available_plaintext = initiator.decrypt(&available_data).unwrap();
    assert_eq!(
        LxstPacket::decode(&available_plaintext).unwrap().signals,
        vec![Signal::from(SignallingStatus::Available)]
    );
}

#[tokio::test]
async fn discover_remote_telephony_peer_uses_recalled_identity_without_path_request() {
    let local_identity = Identity::new();
    let remote_identity = Identity::new();
    let remote_hash = remote_identity.hash;
    let remote_public_key = remote_identity.get_public_key();
    let destination_hash = telephony_destination_hash(&remote_hash);

    let (transport_tx, mut transport_rx) = mpsc::channel(16);
    let endpoint = TelephonyRnsEndpoint::register(transport_tx, &local_identity).unwrap();
    let _listener_registration = transport_rx.recv().await.unwrap();

    let discovery = endpoint.discover_remote_telephony_peer(remote_hash, Duration::from_secs(1));
    let transport = async {
        let rpc = transport_rx.recv().await.unwrap();
        let TransportMessage::Rpc { query, response_tx } = rpc else {
            panic!("expected Rpc, got {rpc:?}");
        };
        assert!(matches!(
            query,
            TransportQuery::RecallDestination { dest } if dest == destination_hash
        ));
        response_tx
            .send(TransportQueryResponse::RecalledDestination(Some(
                recalled_destination(destination_hash, 3, remote_public_key),
            )))
            .unwrap();
    };

    let (peer, ()) = tokio::join!(discovery, transport);
    assert_eq!(
        peer.unwrap(),
        RemoteTelephonyPeer {
            identity_hash: remote_hash,
            destination_hash,
            public_key: remote_public_key,
            hops: 3,
        }
    );
    assert!(
        transport_rx.try_recv().is_err(),
        "no path request for a known peer"
    );
}

#[tokio::test]
async fn discover_remote_telephony_peer_requests_path_when_identity_is_not_recalled() {
    let local_identity = Identity::new();
    let remote_identity = Identity::new();
    let remote_hash = remote_identity.hash;
    let remote_public_key = remote_identity.get_public_key();
    let destination_hash = telephony_destination_hash(&remote_hash);

    let (transport_tx, mut transport_rx) = mpsc::channel(16);
    let endpoint = TelephonyRnsEndpoint::register(transport_tx, &local_identity).unwrap();
    let _listener_registration = transport_rx.recv().await.unwrap();

    let discovery = endpoint.discover_remote_telephony_peer(remote_hash, Duration::from_secs(1));
    let transport = async {
        let rpc = transport_rx.recv().await.unwrap();
        let TransportMessage::Rpc { query, response_tx } = rpc else {
            panic!("expected Rpc, got {rpc:?}");
        };
        assert!(matches!(
            query,
            TransportQuery::RecallDestination { dest } if dest == destination_hash
        ));
        response_tx
            .send(TransportQueryResponse::RecalledDestination(None))
            .unwrap();

        let request_path = transport_rx.recv().await.unwrap();
        let TransportMessage::RequestPath {
            destination_hash: requested_hash,
        } = request_path
        else {
            panic!("expected RequestPath, got {request_path:?}");
        };
        assert_eq!(requested_hash, destination_hash);

        let rpc = transport_rx.recv().await.unwrap();
        let TransportMessage::Rpc { query, response_tx } = rpc else {
            panic!("expected post-request RecallDestination Rpc, got {rpc:?}");
        };
        assert!(matches!(
            query,
            TransportQuery::RecallDestination { dest } if dest == destination_hash
        ));
        response_tx
            .send(TransportQueryResponse::RecalledDestination(Some(
                recalled_destination(destination_hash, 1, remote_public_key),
            )))
            .unwrap();
        assert!(transport_rx.try_recv().is_err());
    };

    let (peer, ()) = tokio::join!(discovery, transport);
    assert_eq!(
        peer.unwrap(),
        RemoteTelephonyPeer {
            identity_hash: remote_hash,
            destination_hash,
            public_key: remote_public_key,
            hops: 1,
        }
    );
}

#[tokio::test]
async fn await_path_to_identity_uses_telephony_destination_hash() {
    let local_identity = Identity::new();
    let remote_identity = Identity::new();
    let remote_hash = remote_identity.hash;
    let destination_hash = telephony_destination_hash(&remote_hash);

    let (transport_tx, mut transport_rx) = mpsc::channel(4);
    let endpoint = TelephonyRnsEndpoint::register(transport_tx, &local_identity).unwrap();
    let _listener_registration = transport_rx.recv().await.unwrap();

    let await_path = endpoint.await_path_to_identity(remote_hash, Duration::from_secs(1));
    let transport = async {
        let message = transport_rx.recv().await.unwrap();
        let TransportMessage::AwaitPath { dest, reply } = message else {
            panic!("expected AwaitPath, got {message:?}");
        };
        assert_eq!(dest, destination_hash);
        reply.send(true).unwrap();
    };

    let (result, ()) = tokio::join!(await_path, transport);
    result.unwrap();
}

#[tokio::test]
async fn endpoint_announce_sends_lxst_telephony_announce_with_public_key() {
    unstamped_announces();
    let identity = Identity::new();
    let destination_hash = telephony_destination_hash(&identity.hash);
    let public_key = identity.get_public_key();

    let (transport_tx, mut transport_rx) = mpsc::channel(4);
    let mut endpoint = TelephonyRnsEndpoint::register(transport_tx, &identity).unwrap();
    let _listener_registration = transport_rx.recv().await.unwrap();

    endpoint.announce().unwrap();
    assert!(endpoint.try_pump_reticulum());

    let (header, payload) = take_outbound(&mut transport_rx);
    assert_eq!(header.destination_hash, destination_hash);
    assert_eq!(
        header.flags.packet_type,
        rns_wire::flags::PacketType::Announce
    );
    assert_eq!(header.context, rns_wire::context::PacketContext::None);

    let announce = AnnounceData::unpack(&payload, header.flags.context_flag).unwrap();
    assert_eq!(announce.public_key, public_key);
    assert_eq!(
        announce.name_hash,
        rns_identity::name_hash::name_hash(TELEPHONY_DESTINATION_NAME)
    );
    let announced_identity = announce.validate(&destination_hash).unwrap();
    assert_eq!(announced_identity.hash, identity.hash);
}

#[tokio::test]
async fn endpoint_announce_fails_closed_without_signer() {
    let identity = Identity::new();
    let public_only = Identity::from_public_key(&identity.get_public_key()).unwrap();

    let (transport_tx, mut transport_rx) = mpsc::channel(4);
    let endpoint = TelephonyRnsEndpoint::register(transport_tx, &public_only).unwrap();
    let _listener_registration = transport_rx.recv().await.unwrap();

    assert!(matches!(endpoint.announce(), Err(Error::NoSigningKey)));
    assert!(transport_rx.try_recv().is_err());
}

#[tokio::test]
async fn begin_outgoing_link_discovers_announce_and_sends_link_request() {
    let local_identity = Identity::new();
    let remote_identity = Identity::new();
    let remote_hash = remote_identity.hash;
    let remote_public_key = remote_identity.get_public_key();
    let destination_hash = telephony_destination_hash(&remote_hash);

    let (transport_tx, mut transport_rx) = mpsc::channel(16);
    let mut endpoint = TelephonyRnsEndpoint::register(transport_tx, &local_identity).unwrap();
    let _listener_registration = transport_rx.recv().await.unwrap();
    let mut core = TelephonyRuntimeCore::new();

    let call = endpoint.begin_outgoing_link(
        &mut core,
        remote_hash,
        Some(Profile::LatencyLow),
        Duration::from_secs(1),
    );
    let transport = async {
        let rpc = transport_rx.recv().await.unwrap();
        let TransportMessage::Rpc { query, response_tx } = rpc else {
            panic!("expected Rpc, got {rpc:?}");
        };
        assert!(matches!(
            query,
            TransportQuery::RecallDestination { dest } if dest == destination_hash
        ));
        response_tx
            .send(TransportQueryResponse::RecalledDestination(None))
            .unwrap();

        let request_path = transport_rx.recv().await.unwrap();
        let TransportMessage::RequestPath {
            destination_hash: requested_hash,
        } = request_path
        else {
            panic!("expected discovery RequestPath, got {request_path:?}");
        };
        assert_eq!(requested_hash, destination_hash);

        let rpc = transport_rx.recv().await.unwrap();
        let TransportMessage::Rpc { query, response_tx } = rpc else {
            panic!("expected post-request RecallDestination Rpc, got {rpc:?}");
        };
        assert!(matches!(
            query,
            TransportQuery::RecallDestination { dest } if dest == destination_hash
        ));
        response_tx
            .send(TransportQueryResponse::RecalledDestination(Some(
                recalled_destination(destination_hash, 2, remote_public_key),
            )))
            .unwrap();

        let await_path = transport_rx.recv().await.unwrap();
        let TransportMessage::AwaitPath { dest, reply } = await_path else {
            panic!("expected AwaitPath, got {await_path:?}");
        };
        assert_eq!(dest, destination_hash);
        reply.send(true).unwrap();

        let rpc = transport_rx.recv().await.unwrap();
        let TransportMessage::Rpc { query, response_tx } = rpc else {
            panic!("expected path table Rpc, got {rpc:?}");
        };
        assert!(matches!(query, TransportQuery::GetPathTable));
        response_tx
            .send(TransportQueryResponse::PathTable(vec![path_entry(
                destination_hash,
                2,
            )]))
            .unwrap();

        answer_no_link_cost(&mut transport_rx, destination_hash).await;

        let register_link = transport_rx.recv().await.unwrap();
        let TransportMessage::RegisterDestination {
            hash: registered_link_id,
            delivery_tx: Some(_),
            ..
        } = register_link
        else {
            panic!("expected link RegisterDestination, got {register_link:?}");
        };

        let (request_header, request_data) = take_outbound(&mut transport_rx);
        assert_eq!(request_header.destination_hash, destination_hash);
        assert_eq!(
            request_header.flags.packet_type,
            rns_wire::flags::PacketType::LinkRequest
        );
        assert!(!request_data.is_empty());

        registered_link_id
    };

    let (link_id, registered_link_id) = tokio::join!(call, transport);
    let link_id = link_id.unwrap();
    assert_eq!(link_id, registered_link_id);
    assert_eq!(core.active_call().unwrap().link_id, link_id);
    assert_eq!(core.active_call().unwrap().remote_identity, remote_hash);
}

#[tokio::test]
async fn telephony_service_registered_helper_wires_channels_and_lifecycle() {
    let local_identity = Identity::new();
    let destination_hash = telephony_destination_hash(&local_identity.hash);
    let (transport_tx, mut transport_rx) = mpsc::channel(4);
    let TelephonyServiceParts {
        service,
        control_tx,
        mut event_rx,
    } = TelephonyService::registered_with_config(
        transport_tx,
        &local_identity,
        TelephonyServiceConfig {
            poll_interval: Duration::from_millis(100),
            announce_on_start: false,
            ..TelephonyServiceConfig::default()
        },
        TelephonyServiceChannelConfig {
            control_capacity: 0,
            event_capacity: 0,
        },
    )
    .unwrap();

    let register = transport_rx.recv().await.unwrap();
    let TransportMessage::RegisterDestination {
        hash: registered_hash,
        app_name,
        delivery_tx: Some(_),
    } = register
    else {
        panic!("expected RegisterDestination, got {register:?}");
    };
    assert_eq!(registered_hash, destination_hash);
    assert_eq!(app_name, TELEPHONY_DESTINATION_NAME);

    let service_task = tokio::spawn(service.run());
    control_tx.send(TelephonyControl::Shutdown).await.unwrap();

    let stopped = timeout(Duration::from_secs(1), event_rx.recv())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(stopped, TelephonyServiceEvent::Stopped);
    service_task.await.unwrap();

    assert_deregistered_destination(&mut transport_rx, destination_hash);
}

#[tokio::test(start_paused = true)]
async fn telephony_service_announces_once_after_first_job_interval() {
    unstamped_announces();
    let local_identity = Identity::new();
    let destination_hash = telephony_destination_hash(&local_identity.hash);
    let (transport_tx, mut transport_rx) = mpsc::channel(8);
    let TelephonyServiceParts {
        service,
        control_tx,
        mut event_rx,
    } = TelephonyService::registered_with_config(
        transport_tx,
        &local_identity,
        TelephonyServiceConfig {
            poll_interval: Duration::from_millis(10),
            ..TelephonyServiceConfig::default()
        },
        TelephonyServiceChannelConfig::default(),
    )
    .unwrap();

    let _listener_registration = transport_rx.recv().await.unwrap();
    let service_task = tokio::spawn(service.run());

    assert!(
        timeout(Duration::from_millis(4_900), transport_rx.recv())
            .await
            .is_err(),
        "Python Telephone does not announce during construction"
    );
    let announce = timeout(Duration::from_millis(200), transport_rx.recv())
        .await
        .unwrap()
        .unwrap();
    let TransportMessage::Outbound(announce) = announce else {
        panic!("expected telephony announce Outbound, got {announce:?}");
    };
    let (header, data_offset) = rns_wire::header::PacketHeader::unpack(&announce.raw).unwrap();
    assert_eq!(header.destination_hash, destination_hash);
    assert_eq!(
        header.flags.packet_type,
        rns_wire::flags::PacketType::Announce
    );
    let announce_data =
        AnnounceData::unpack(&announce.raw[data_offset..], header.flags.context_flag).unwrap();
    announce_data.validate(&destination_hash).unwrap();
    assert!(
        timeout(Duration::from_secs(60), transport_rx.recv())
            .await
            .is_err(),
        "no startup announce burst by default"
    );

    control_tx.send(TelephonyControl::Shutdown).await.unwrap();
    let stopped = timeout(Duration::from_secs(1), event_rx.recv())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(stopped, TelephonyServiceEvent::Stopped);
    service_task.await.unwrap();
}

/// Retries are spaced past a second: Reticulum 1.6.2 holds back a second
/// announce from the same second (`Destination.announce`).
#[tokio::test]
async fn telephony_service_startup_announce_burst_is_opt_in() {
    unstamped_announces();
    let local_identity = Identity::new();
    let destination_hash = telephony_destination_hash(&local_identity.hash);
    let (transport_tx, mut transport_rx) = mpsc::channel(8);
    let TelephonyServiceParts {
        service,
        control_tx,
        mut event_rx,
    } = TelephonyService::registered_with_config(
        transport_tx,
        &local_identity,
        TelephonyServiceConfig {
            poll_interval: Duration::from_millis(5),
            announce_interval: None,
            startup_announce_retry_interval: Some(Duration::from_millis(1100)),
            startup_announce_retries: 2,
            ..TelephonyServiceConfig::default()
        },
        TelephonyServiceChannelConfig::default(),
    )
    .unwrap();

    let _listener_registration = transport_rx.recv().await.unwrap();
    let service_task = tokio::spawn(service.run());

    for _ in 0..3 {
        let announce = timeout(Duration::from_secs(6), transport_rx.recv())
            .await
            .unwrap()
            .unwrap();
        let TransportMessage::Outbound(announce) = announce else {
            panic!("expected telephony announce Outbound, got {announce:?}");
        };
        let (header, data_offset) = rns_wire::header::PacketHeader::unpack(&announce.raw).unwrap();
        assert_eq!(header.destination_hash, destination_hash);
        assert_eq!(
            header.flags.packet_type,
            rns_wire::flags::PacketType::Announce
        );
        AnnounceData::unpack(&announce.raw[data_offset..], header.flags.context_flag)
            .unwrap()
            .validate(&destination_hash)
            .unwrap();
    }

    assert!(
        timeout(Duration::from_millis(1500), transport_rx.recv())
            .await
            .is_err(),
        "service should stop startup announces after configured retry count"
    );

    control_tx.send(TelephonyControl::Shutdown).await.unwrap();
    let stopped = timeout(Duration::from_secs(1), event_rx.recv())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(stopped, TelephonyServiceEvent::Stopped);
    service_task.await.unwrap();
}

#[tokio::test]
async fn telephony_service_announce_control_queues_telephony_announce() {
    unstamped_announces();
    let local_identity = Identity::new();
    let destination_hash = telephony_destination_hash(&local_identity.hash);
    let (transport_tx, mut transport_rx) = mpsc::channel(8);
    let TelephonyServiceParts {
        service,
        control_tx,
        mut event_rx,
    } = TelephonyService::registered_with_config(
        transport_tx,
        &local_identity,
        TelephonyServiceConfig {
            announce_on_start: false,
            announce_interval: None,
            ..TelephonyServiceConfig::default()
        },
        TelephonyServiceChannelConfig::default(),
    )
    .unwrap();

    let _listener_registration = transport_rx.recv().await.unwrap();
    let service_task = tokio::spawn(service.run());

    control_tx.send(TelephonyControl::Announce).await.unwrap();
    let announce = timeout(Duration::from_secs(1), transport_rx.recv())
        .await
        .unwrap()
        .unwrap();
    let TransportMessage::Outbound(announce) = announce else {
        panic!("expected telephony announce Outbound, got {announce:?}");
    };
    let (header, data_offset) = rns_wire::header::PacketHeader::unpack(&announce.raw).unwrap();
    assert_eq!(header.destination_hash, destination_hash);
    assert_eq!(
        header.flags.packet_type,
        rns_wire::flags::PacketType::Announce
    );
    AnnounceData::unpack(&announce.raw[data_offset..], header.flags.context_flag)
        .unwrap()
        .validate(&destination_hash)
        .unwrap();

    control_tx.send(TelephonyControl::Shutdown).await.unwrap();
    let stopped = timeout(Duration::from_secs(1), event_rx.recv())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(stopped, TelephonyServiceEvent::Stopped);
    service_task.await.unwrap();
}

#[tokio::test]
async fn telephony_service_outgoing_discovery_does_not_block_controls() {
    unstamped_announces();
    let local_identity = Identity::new();
    let remote_identity = Identity::new();
    let remote_hash = remote_identity.hash;
    let local_destination_hash = telephony_destination_hash(&local_identity.hash);
    let remote_destination_hash = telephony_destination_hash(&remote_hash);

    let (transport_tx, mut transport_rx) = mpsc::channel(16);
    let endpoint = TelephonyRnsEndpoint::register(transport_tx, &local_identity).unwrap();
    let _listener_registration = transport_rx.recv().await.unwrap();

    let (control_tx, control_rx) = mpsc::channel(8);
    let (event_tx, mut event_rx) = mpsc::channel(8);
    let service = TelephonyService::with_config(
        endpoint,
        TelephonyRuntimeCore::new(),
        control_rx,
        event_tx,
        TelephonyServiceConfig {
            poll_interval: Duration::from_millis(20),
            announce_on_start: false,
            announce_interval: None,
            ..TelephonyServiceConfig::default()
        },
    );
    let service_task = tokio::spawn(service.run());

    control_tx
        .send(TelephonyControl::Call {
            remote_identity: remote_hash,
            profile: Some(Profile::QualityMedium),
            mode: None,
            discovery_timeout: Duration::from_millis(100),
        })
        .await
        .unwrap();

    let event = timeout(Duration::from_secs(1), event_rx.recv())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        event,
        TelephonyServiceEvent::OutgoingCallPending {
            remote_identity: remote_hash,
        }
    );

    let rpc = transport_rx.recv().await.unwrap();
    let TransportMessage::Rpc { query, response_tx } = rpc else {
        panic!("expected RecallDestination Rpc, got {rpc:?}");
    };
    assert!(matches!(
        query,
        TransportQuery::RecallDestination { dest } if dest == remote_destination_hash
    ));

    control_tx.send(TelephonyControl::Announce).await.unwrap();
    let announce = timeout(Duration::from_secs(1), transport_rx.recv())
        .await
        .unwrap()
        .unwrap();
    let TransportMessage::Outbound(announce) = announce else {
        panic!("expected telephony announce while discovery is pending, got {announce:?}");
    };
    let (header, _data_offset) = rns_wire::header::PacketHeader::unpack(&announce.raw).unwrap();
    assert_eq!(header.destination_hash, local_destination_hash);
    assert_eq!(
        header.flags.packet_type,
        rns_wire::flags::PacketType::Announce
    );

    response_tx
        .send(TransportQueryResponse::RecalledDestination(None))
        .unwrap();

    let request_path = transport_rx.recv().await.unwrap();
    let TransportMessage::RequestPath { destination_hash } = request_path else {
        panic!("expected RequestPath, got {request_path:?}");
    };
    assert_eq!(destination_hash, remote_destination_hash);

    let rpc = transport_rx.recv().await.unwrap();
    let TransportMessage::Rpc { query, response_tx } = rpc else {
        panic!("expected post-request RecallDestination Rpc, got {rpc:?}");
    };
    assert!(matches!(
        query,
        TransportQuery::RecallDestination { dest } if dest == remote_destination_hash
    ));
    response_tx
        .send(TransportQueryResponse::RecalledDestination(None))
        .unwrap();

    let event = timeout(Duration::from_secs(1), event_rx.recv())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        event,
        TelephonyServiceEvent::OutgoingCallFailed {
            remote_identity: remote_hash,
            message: Error::RemoteTelephonyPeerNotDiscovered.to_string(),
        }
    );
    let event = timeout(Duration::from_secs(1), event_rx.recv())
        .await
        .unwrap()
        .unwrap();
    assert!(matches!(
        event,
        TelephonyServiceEvent::Snapshot(TelephonyRuntimeSnapshot {
            active_call: None,
            ..
        })
    ));

    control_tx.send(TelephonyControl::Shutdown).await.unwrap();
    let stopped = timeout(Duration::from_secs(1), event_rx.recv())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(stopped, TelephonyServiceEvent::Stopped);
    service_task.await.unwrap();
}

#[tokio::test]
async fn telephony_service_call_control_discovers_peer_and_emits_started() {
    let local_identity = Identity::new();
    let remote_identity = Identity::new();
    let remote_hash = remote_identity.hash;
    let local_destination_hash = telephony_destination_hash(&local_identity.hash);
    let remote_public_key = remote_identity.get_public_key();
    let destination_hash = telephony_destination_hash(&remote_hash);

    let (transport_tx, mut transport_rx) = mpsc::channel(16);
    let endpoint = TelephonyRnsEndpoint::register(transport_tx, &local_identity).unwrap();
    let _listener_registration = transport_rx.recv().await.unwrap();

    let (control_tx, control_rx) = mpsc::channel(8);
    let (event_tx, mut event_rx) = mpsc::channel(8);
    let service = TelephonyService::with_config(
        endpoint,
        TelephonyRuntimeCore::new(),
        control_rx,
        event_tx,
        TelephonyServiceConfig {
            poll_interval: Duration::from_millis(100),
            announce_on_start: false,
            ..TelephonyServiceConfig::default()
        },
    );
    let service_task = tokio::spawn(service.run());

    control_tx
        .send(TelephonyControl::Call {
            remote_identity: remote_hash,
            profile: Some(Profile::LatencyLow),
            mode: None,
            discovery_timeout: Duration::from_secs(1),
        })
        .await
        .unwrap();

    let event = timeout(Duration::from_secs(1), event_rx.recv())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        event,
        TelephonyServiceEvent::OutgoingCallPending {
            remote_identity: remote_hash,
        }
    );

    let rpc = transport_rx.recv().await.unwrap();
    let TransportMessage::Rpc { query, response_tx } = rpc else {
        panic!("expected Rpc, got {rpc:?}");
    };
    assert!(matches!(
        query,
        TransportQuery::RecallDestination { dest } if dest == destination_hash
    ));
    response_tx
        .send(TransportQueryResponse::RecalledDestination(None))
        .unwrap();

    let request_path = transport_rx.recv().await.unwrap();
    let TransportMessage::RequestPath {
        destination_hash: requested_hash,
    } = request_path
    else {
        panic!("expected discovery RequestPath, got {request_path:?}");
    };
    assert_eq!(requested_hash, destination_hash);

    let rpc = transport_rx.recv().await.unwrap();
    let TransportMessage::Rpc { query, response_tx } = rpc else {
        panic!("expected post-request RecallDestination Rpc, got {rpc:?}");
    };
    assert!(matches!(
        query,
        TransportQuery::RecallDestination { dest } if dest == destination_hash
    ));
    response_tx
        .send(TransportQueryResponse::RecalledDestination(Some(
            recalled_destination(destination_hash, 1, remote_public_key),
        )))
        .unwrap();

    let await_path = transport_rx.recv().await.unwrap();
    let TransportMessage::AwaitPath { dest, reply } = await_path else {
        panic!("expected AwaitPath, got {await_path:?}");
    };
    assert_eq!(dest, destination_hash);
    reply.send(true).unwrap();

    let rpc = transport_rx.recv().await.unwrap();
    let TransportMessage::Rpc { query, response_tx } = rpc else {
        panic!("expected path table Rpc, got {rpc:?}");
    };
    assert!(matches!(query, TransportQuery::GetPathTable));
    response_tx
        .send(TransportQueryResponse::PathTable(vec![path_entry(
            destination_hash,
            1,
        )]))
        .unwrap();

    answer_no_link_cost(&mut transport_rx, destination_hash).await;

    let register_link = transport_rx.recv().await.unwrap();
    let TransportMessage::RegisterDestination {
        hash: registered_link_id,
        delivery_tx: Some(_),
        ..
    } = register_link
    else {
        panic!("expected link RegisterDestination, got {register_link:?}");
    };

    let (request_header, _) = take_outbound(&mut transport_rx);
    assert_eq!(
        request_header.flags.packet_type,
        rns_wire::flags::PacketType::LinkRequest
    );

    let event = timeout(Duration::from_secs(1), event_rx.recv())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        event,
        TelephonyServiceEvent::OutgoingCallStarted {
            link_id: registered_link_id,
            remote_identity: remote_hash,
        }
    );

    let event = timeout(Duration::from_secs(1), event_rx.recv())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        event,
        TelephonyServiceEvent::Snapshot(TelephonyRuntimeSnapshot {
            external_busy: false,
            pending_link_count: 0,
            active_call: Some(ActiveCallSnapshot {
                link_id: registered_link_id,
                remote_identity: remote_hash,
                role: CallRole::Outgoing,
                status: SignallingStatus::Calling,
                profile: Some(Profile::LatencyLow),
                mode: None,
                answered: false,
                transmit_squelched: false,
            }),
        })
    );

    control_tx.send(TelephonyControl::Shutdown).await.unwrap();
    let event = timeout(Duration::from_secs(1), event_rx.recv())
        .await
        .unwrap()
        .unwrap();
    let TelephonyServiceEvent::Drive(step) = event else {
        panic!("expected Drive event, got {event:?}");
    };
    assert_eq!(
        step.step.commands,
        vec![
            TelephonyCommand::TeardownLink {
                link_id: registered_link_id,
            },
            TelephonyCommand::StopAudioPipelines {
                link_id: registered_link_id,
            },
            TelephonyCommand::CallTerminated {
                link_id: registered_link_id,
                reason: None,
            },
        ]
    );
    assert_eq!(
        step.effects,
        vec![
            TelephonyCommandEffect::Noop,
            TelephonyCommandEffect::Noop,
            TelephonyCommandEffect::Noop,
        ]
    );

    let event = timeout(Duration::from_secs(1), event_rx.recv())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        event,
        TelephonyServiceEvent::CallTerminated {
            link_id: registered_link_id,
            reason: None,
        }
    );

    let event = timeout(Duration::from_secs(1), event_rx.recv())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        event,
        TelephonyServiceEvent::Snapshot(TelephonyRuntimeSnapshot {
            external_busy: false,
            pending_link_count: 0,
            active_call: None,
        })
    );

    let stopped = timeout(Duration::from_secs(1), event_rx.recv())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(stopped, TelephonyServiceEvent::Stopped);
    service_task.await.unwrap();

    assert_deregistered_link(&mut transport_rx, registered_link_id);
    assert_deregistered_destination(&mut transport_rx, local_destination_hash);
}

#[tokio::test]
async fn telephony_service_send_opus_frames_queues_decodeable_quality_media() {
    let (sender, receiver) = active_link_pair();
    let link_id = sender.link_id;
    let profile = Profile::QualityMedium;
    let frame = synthetic_frame_for_profile(profile);
    let local_identity = Identity::new();
    let remote_identity = identity(0xA7);

    let (transport_tx, mut transport_rx) = mpsc::channel(4);
    let mut endpoint = TelephonyRnsEndpoint::register(transport_tx, &local_identity).unwrap();
    let _listener_registration = transport_rx.try_recv().unwrap();
    let (_event_tx, event_rx) = mpsc::channel(1);
    endpoint.outgoing_links.insert(
        link_id,
        OutgoingLinkState {
            link: sender,
            event_rx,
            endpoint: None,
        },
    );

    let mut core = TelephonyRuntimeCore::new();
    core.start_outgoing_call(link_id, remote_identity, Some(profile))
        .unwrap();
    for status in [
        SignallingStatus::Available,
        SignallingStatus::Ringing,
        SignallingStatus::Connecting,
        SignallingStatus::Established,
    ] {
        core.accept_lxst_plaintext(link_id, &packet([Signal::from(status)]))
            .unwrap();
    }

    let (_control_tx, control_rx) = mpsc::channel(1);
    let (event_tx, mut service_events) = mpsc::channel(4);
    let mut service = TelephonyService::new(endpoint, core, control_rx, event_tx);

    service
        .send_opus_frames(profile, vec![frame.clone()])
        .await
        .unwrap();
    let first_encoder_generation = service.media.opus_encoder_generation;
    assert_eq!(
        service_events.recv().await.unwrap(),
        TelephonyServiceEvent::MediaSent {
            link_id,
            frames: 1,
            packets: 1,
        }
    );

    let (header, encrypted) = take_outbound(&mut transport_rx);
    assert_eq!(header.destination_hash, link_id);
    assert_eq!(header.context, rns_wire::context::PacketContext::None);

    let plaintext = receiver.decrypt(&encrypted).unwrap();
    let packet = LxstPacket::decode(&plaintext).unwrap();
    assert_eq!(packet.frames.len(), 1);
    assert_eq!(packet.frames[0].codec, CodecKind::Opus);
    assert_eq!(packet.frames[0].payload[0] & 0x03, 0x03);
    assert_eq!(packet.frames[0].payload[1] & 0x3F, 3);
    assert!(packet.frames[0].payload.len() <= profile.opus_payload_ceiling_bytes().unwrap());

    let mut decoder = OpusDecoderState::new(profile).unwrap();
    let decoded = decoder.decode_frame(&packet.frames[0]).unwrap();
    assert_eq!(decoded.channels, profile.channels());
    assert_eq!(decoded.sample_frames(), profile.sample_frames_per_packet());

    service
        .send_opus_frames(profile, vec![synthetic_frame_for_profile(profile)])
        .await
        .unwrap();
    assert_eq!(
        service.media.opus_encoder_generation,
        first_encoder_generation
    );
    assert_eq!(
        service_events.recv().await.unwrap(),
        TelephonyServiceEvent::MediaSent {
            link_id,
            frames: 1,
            packets: 1,
        }
    );
    let (_header, _encrypted) = take_outbound(&mut transport_rx);

    assert!(matches!(
        service
            .send_opus_frames(
                Profile::LatencyLow,
                vec![synthetic_frame_for_profile(Profile::LatencyLow)]
            )
            .await,
        Err(Error::MediaProfileMismatch {
            active: Profile::QualityMedium,
            requested: Profile::LatencyLow,
        })
    ));

    let _commands = service.core.hangup_active(false).unwrap();
    service.refresh_active_timeout();
    assert!(service.media.opus_encoder.is_none());
}

#[tokio::test]
async fn telephony_service_pumps_owned_opus_stream_in_bounded_batches() {
    let (sender, receiver) = active_link_pair();
    let link_id = sender.link_id;
    let profile = Profile::LatencyLow;
    let local_identity = Identity::new();
    let remote_identity = identity(0xA9);

    let (transport_tx, mut transport_rx) = mpsc::channel(16);
    let mut endpoint = TelephonyRnsEndpoint::register(transport_tx, &local_identity).unwrap();
    let _listener_registration = transport_rx.try_recv().unwrap();
    let (_event_tx, event_rx) = mpsc::channel(1);
    endpoint.outgoing_links.insert(
        link_id,
        OutgoingLinkState {
            link: sender,
            event_rx,
            endpoint: None,
        },
    );

    let mut core = TelephonyRuntimeCore::new();
    core.start_outgoing_call(link_id, remote_identity, Some(profile))
        .unwrap();
    for status in [
        SignallingStatus::Available,
        SignallingStatus::Ringing,
        SignallingStatus::Connecting,
        SignallingStatus::Established,
    ] {
        core.accept_lxst_plaintext(link_id, &packet([Signal::from(status)]))
            .unwrap();
    }

    let (_control_tx, control_rx) = mpsc::channel(1);
    let (event_tx, mut service_events) = mpsc::channel(8);
    let mut service = TelephonyService::with_config(
        endpoint,
        core,
        control_rx,
        event_tx,
        TelephonyServiceConfig {
            media_frames_per_tick: 2,
            ..TelephonyServiceConfig::default()
        },
    );
    let (frame_tx, frame_rx) = mpsc::channel(8);
    for _ in 0..5 {
        frame_tx
            .try_send(synthetic_frame_for_profile(profile))
            .unwrap();
    }
    drop(frame_tx);

    service.start_opus_stream(profile, frame_rx).await.unwrap();
    assert_eq!(
        service_events.recv().await.unwrap(),
        TelephonyServiceEvent::OpusTransmitStreamStarted { link_id, profile }
    );

    let mut decoder = OpusDecoderState::new(profile).unwrap();
    for expected_frames in [2, 2, 1] {
        assert!(service.pump_opus_stream().await);
        assert_eq!(
            service_events.recv().await.unwrap(),
            TelephonyServiceEvent::MediaSent {
                link_id,
                frames: expected_frames,
                packets: expected_frames,
            }
        );

        for _ in 0..expected_frames {
            let (header, encrypted) = take_outbound(&mut transport_rx);
            assert_eq!(header.destination_hash, link_id);
            assert_eq!(header.context, rns_wire::context::PacketContext::None);
            let plaintext = receiver.decrypt(&encrypted).unwrap();
            let packet = LxstPacket::decode(&plaintext).unwrap();
            assert_eq!(packet.frames.len(), 1);
            assert_eq!(packet.frames[0].codec, CodecKind::Opus);
            let decoded = decoder.decode_frame(&packet.frames[0]).unwrap();
            assert_eq!(decoded.channels, profile.channels());
            assert_eq!(decoded.sample_frames(), profile.sample_frames_per_packet());
        }
    }

    assert_eq!(
        service_events.recv().await.unwrap(),
        TelephonyServiceEvent::OpusTransmitStreamStopped {
            link_id,
            profile,
            reason: OpusTransmitStreamStopReason::SourceClosed,
        }
    );
    assert!(service.media.opus_transmit_stream.is_none());
    assert_eq!(service.media.opus_encoder_generation, 1);
}

#[tokio::test]
async fn telephony_service_decodes_a_bounded_number_of_frames_per_packet() {
    let (sender, receiver) = active_link_pair();
    let link_id = sender.link_id;
    let profile = Profile::QualityMedium;
    let local_identity = Identity::new();
    let (transport_tx, mut transport_rx) = mpsc::channel(4);
    let mut endpoint = TelephonyRnsEndpoint::register(transport_tx, &local_identity).unwrap();
    let _listener_registration = transport_rx.try_recv().unwrap();
    let (link_event_tx, event_rx) = mpsc::channel(4);
    endpoint.outgoing_links.insert(
        link_id,
        OutgoingLinkState {
            link: sender,
            event_rx,
            endpoint: None,
        },
    );
    let mut core = TelephonyRuntimeCore::new();
    core.start_outgoing_call(link_id, identity(0xA9), Some(profile))
        .unwrap();
    for status in [
        SignallingStatus::Available,
        SignallingStatus::Ringing,
        SignallingStatus::Connecting,
        SignallingStatus::Established,
    ] {
        core.accept_lxst_plaintext(link_id, &packet([Signal::from(status)]))
            .unwrap();
    }
    let (_control_tx, control_rx) = mpsc::channel(1);
    let (event_tx, mut service_events) = mpsc::channel(16);
    let mut service = TelephonyService::new(endpoint, core, control_rx, event_tx);
    let mut encoder = OpusEncoderState::new(profile).unwrap();
    let frames = (0..media::MAX_FRAMES_PER_PACKET + 4)
        .map(|_| {
            encoder
                .encode_frame(&synthetic_frame_for_profile(profile))
                .unwrap()
        })
        .collect();
    let plaintext = LxstPacket {
        signals: Vec::new(),
        frames,
    }
    .encode()
    .unwrap();
    let encrypted = receiver.encrypt(&plaintext).unwrap();
    link_event_tx
        .try_send(DestinationEvent::InboundPacket {
            interface_owner: None,
            raw: Bytes::from(link_data_packet(
                link_id,
                rns_wire::context::PacketContext::None,
                &encrypted,
            )),
            interface_id: 1,
            metrics: PacketMetrics::default(),
        })
        .unwrap();
    assert!(service.drive_ready().await);
    drop(service);
    let mut decoded = None;
    while let Some(event) = service_events.recv().await {
        if let TelephonyServiceEvent::OpusFramesReceived { frames, .. } = event {
            decoded = Some(frames.len());
        }
    }
    assert_eq!(decoded, Some(media::MAX_FRAMES_PER_PACKET));
}

#[tokio::test]
async fn telephony_service_decodes_inbound_opus_frames_with_call_profile() {
    let (sender, receiver) = active_link_pair();
    let link_id = sender.link_id;
    let profile = Profile::QualityMedium;
    let local_identity = Identity::new();
    let remote_identity = identity(0xA8);

    let (transport_tx, mut transport_rx) = mpsc::channel(4);
    let mut endpoint = TelephonyRnsEndpoint::register(transport_tx, &local_identity).unwrap();
    let _listener_registration = transport_rx.try_recv().unwrap();
    let (link_event_tx, event_rx) = mpsc::channel(4);
    endpoint.outgoing_links.insert(
        link_id,
        OutgoingLinkState {
            link: sender,
            event_rx,
            endpoint: None,
        },
    );

    let mut core = TelephonyRuntimeCore::new();
    core.start_outgoing_call(link_id, remote_identity, Some(profile))
        .unwrap();
    for status in [
        SignallingStatus::Available,
        SignallingStatus::Ringing,
        SignallingStatus::Connecting,
        SignallingStatus::Established,
    ] {
        core.accept_lxst_plaintext(link_id, &packet([Signal::from(status)]))
            .unwrap();
    }

    let (_control_tx, control_rx) = mpsc::channel(1);
    let (event_tx, mut service_events) = mpsc::channel(8);
    let mut service = TelephonyService::new(endpoint, core, control_rx, event_tx);
    let mut encoder = OpusEncoderState::new(profile).unwrap();

    for expected_generation in [1, 1] {
        let opus_frame = encoder
            .encode_frame(&synthetic_frame_for_profile(profile))
            .unwrap();
        let plaintext = LxstPacket::frame(opus_frame).encode().unwrap();
        let encrypted = receiver.encrypt(&plaintext).unwrap();
        link_event_tx
            .try_send(DestinationEvent::InboundPacket {
                interface_owner: None,
                raw: Bytes::from(link_data_packet(
                    link_id,
                    rns_wire::context::PacketContext::None,
                    &encrypted,
                )),
                interface_id: 1,
                metrics: PacketMetrics::default(),
            })
            .unwrap();

        assert!(service.drive_ready().await);
        assert!(matches!(
            service_events.recv().await.unwrap(),
            TelephonyServiceEvent::Drive(_)
        ));
        assert_eq!(
            service_events.recv().await.unwrap(),
            TelephonyServiceEvent::MediaReceived { link_id, frames: 1 }
        );
        let decoded = service_events.recv().await.unwrap();
        let TelephonyServiceEvent::OpusFramesReceived {
            link_id: decoded_link,
            profile: decoded_profile,
            frames,
        } = decoded
        else {
            panic!("expected decoded Opus frames event, got {decoded:?}");
        };
        assert_eq!(decoded_link, link_id);
        assert_eq!(decoded_profile, profile);
        assert_eq!(frames.len(), 1);
        assert_eq!(frames[0].channels, profile.channels());
        assert_eq!(
            frames[0].sample_frames(),
            profile.sample_frames_per_packet()
        );
        assert!(matches!(
            service_events.recv().await.unwrap(),
            TelephonyServiceEvent::Snapshot(_)
        ));
        assert_eq!(service.media.opus_decoder_generation, expected_generation);
    }
}

#[tokio::test]
async fn telephony_service_delivers_decoded_opus_to_receive_stream() {
    let profile = Profile::LatencyLow;
    let (mut service, receiver, link_id, link_event_tx, mut service_events) =
        established_outgoing_service(profile, 0xAA, 16);
    let (sink_tx, mut sink_rx) = mpsc::channel(4);

    service.start_opus_receive_stream(sink_tx).await.unwrap();
    assert_eq!(
        service_events.recv().await.unwrap(),
        TelephonyServiceEvent::OpusReceiveStreamStarted { link_id, profile }
    );

    let mut encoder = OpusEncoderState::new(profile).unwrap();
    queue_inbound_opus_frame(
        &link_event_tx,
        &receiver,
        link_id,
        &mut encoder,
        synthetic_frame_for_profile(profile),
    );

    assert!(service.drive_ready().await);
    assert!(matches!(
        service_events.recv().await.unwrap(),
        TelephonyServiceEvent::Drive(_)
    ));
    assert_eq!(
        service_events.recv().await.unwrap(),
        TelephonyServiceEvent::MediaReceived { link_id, frames: 1 }
    );
    assert!(matches!(
        service_events.recv().await.unwrap(),
        TelephonyServiceEvent::OpusFramesReceived {
            link_id: event_link,
            profile: event_profile,
            frames,
        } if event_link == link_id
            && event_profile == profile
            && frames.len() == 1
    ));
    assert_eq!(
        service_events.recv().await.unwrap(),
        TelephonyServiceEvent::OpusReceiveStreamFrames {
            link_id,
            profile,
            frames: 1,
            dropped: 0,
        }
    );
    assert!(matches!(
        service_events.recv().await.unwrap(),
        TelephonyServiceEvent::Snapshot(_)
    ));

    let delivered = sink_rx.try_recv().unwrap();
    assert_eq!(delivered.channels, profile.channels());
    assert_eq!(
        delivered.sample_frames(),
        profile.sample_frames_per_packet()
    );

    assert!(
        service
            .stop_opus_receive_stream(OpusReceiveStreamStopReason::Requested)
            .await
    );
    assert_eq!(
        service_events.recv().await.unwrap(),
        TelephonyServiceEvent::OpusReceiveStreamStopped {
            link_id,
            profile,
            reason: OpusReceiveStreamStopReason::Requested,
        }
    );
}

#[tokio::test]
async fn telephony_service_reports_receive_stream_backpressure() {
    let profile = Profile::LatencyLow;
    let (mut service, receiver, link_id, link_event_tx, mut service_events) =
        established_outgoing_service(profile, 0xAB, 16);
    let (sink_tx, mut sink_rx) = mpsc::channel(1);
    let queued = synthetic_frame_for_profile(profile);
    sink_tx.try_send(queued.clone()).unwrap();

    service.start_opus_receive_stream(sink_tx).await.unwrap();
    assert_eq!(
        service_events.recv().await.unwrap(),
        TelephonyServiceEvent::OpusReceiveStreamStarted { link_id, profile }
    );

    let mut encoder = OpusEncoderState::new(profile).unwrap();
    queue_inbound_opus_frame(
        &link_event_tx,
        &receiver,
        link_id,
        &mut encoder,
        synthetic_frame_for_profile(profile),
    );

    assert!(service.drive_ready().await);
    assert!(matches!(
        service_events.recv().await.unwrap(),
        TelephonyServiceEvent::Drive(_)
    ));
    assert_eq!(
        service_events.recv().await.unwrap(),
        TelephonyServiceEvent::MediaReceived { link_id, frames: 1 }
    );
    assert!(matches!(
        service_events.recv().await.unwrap(),
        TelephonyServiceEvent::OpusFramesReceived { .. }
    ));
    assert_eq!(
        service_events.recv().await.unwrap(),
        TelephonyServiceEvent::OpusReceiveStreamFrames {
            link_id,
            profile,
            frames: 0,
            dropped: 1,
        }
    );
    assert!(service.media.opus_receive_stream.is_some());
    assert_eq!(sink_rx.try_recv().unwrap(), queued);
}

#[tokio::test]
async fn telephony_service_stops_receive_stream_when_sink_closes() {
    let profile = Profile::LatencyLow;
    let (mut service, receiver, link_id, link_event_tx, mut service_events) =
        established_outgoing_service(profile, 0xAC, 16);
    let (sink_tx, sink_rx) = mpsc::channel(1);
    drop(sink_rx);

    service.start_opus_receive_stream(sink_tx).await.unwrap();
    assert_eq!(
        service_events.recv().await.unwrap(),
        TelephonyServiceEvent::OpusReceiveStreamStarted { link_id, profile }
    );

    let mut encoder = OpusEncoderState::new(profile).unwrap();
    queue_inbound_opus_frame(
        &link_event_tx,
        &receiver,
        link_id,
        &mut encoder,
        synthetic_frame_for_profile(profile),
    );

    assert!(service.drive_ready().await);
    assert!(matches!(
        service_events.recv().await.unwrap(),
        TelephonyServiceEvent::Drive(_)
    ));
    assert_eq!(
        service_events.recv().await.unwrap(),
        TelephonyServiceEvent::MediaReceived { link_id, frames: 1 }
    );
    assert!(matches!(
        service_events.recv().await.unwrap(),
        TelephonyServiceEvent::OpusFramesReceived { .. }
    ));
    assert_eq!(
        service_events.recv().await.unwrap(),
        TelephonyServiceEvent::OpusReceiveStreamStopped {
            link_id,
            profile,
            reason: OpusReceiveStreamStopReason::SinkClosed,
        }
    );
    assert!(service.media.opus_receive_stream.is_none());
}

#[tokio::test]
async fn telephony_service_stops_media_streams_when_call_ends() {
    let profile = Profile::LatencyLow;
    let (mut service, _receiver, link_id, _link_event_tx, mut service_events, _transport_rx) =
        established_outgoing_service_with_transport(profile, 0xAD, 16);
    let (_source_tx, source_rx) = mpsc::channel(1);
    let (sink_tx, _sink_rx) = mpsc::channel(1);

    service.start_opus_stream(profile, source_rx).await.unwrap();
    assert_eq!(
        service_events.recv().await.unwrap(),
        TelephonyServiceEvent::OpusTransmitStreamStarted { link_id, profile }
    );
    service.start_opus_receive_stream(sink_tx).await.unwrap();
    assert_eq!(
        service_events.recv().await.unwrap(),
        TelephonyServiceEvent::OpusReceiveStreamStarted { link_id, profile }
    );

    let commands = service.core.hangup_active(false);
    service.control_commands(commands).await.unwrap();
    assert!(matches!(
        service_events.recv().await.unwrap(),
        TelephonyServiceEvent::Drive(_)
    ));
    assert_eq!(
        service_events.recv().await.unwrap(),
        TelephonyServiceEvent::CallTerminated {
            link_id,
            reason: None,
        }
    );
    assert_eq!(
        service_events.recv().await.unwrap(),
        TelephonyServiceEvent::OpusTransmitStreamStopped {
            link_id,
            profile,
            reason: OpusTransmitStreamStopReason::CallEnded,
        }
    );
    assert_eq!(
        service_events.recv().await.unwrap(),
        TelephonyServiceEvent::OpusReceiveStreamStopped {
            link_id,
            profile,
            reason: OpusReceiveStreamStopReason::CallEnded,
        }
    );
    assert_eq!(
        service_events.recv().await.unwrap(),
        TelephonyServiceEvent::Snapshot(TelephonyRuntimeSnapshot {
            external_busy: false,
            pending_link_count: 0,
            active_call: None,
        })
    );
    assert!(service.media.opus_transmit_stream.is_none());
    assert!(service.media.opus_receive_stream.is_none());
}

#[tokio::test]
async fn telephony_service_stops_media_streams_on_remote_link_close() {
    let profile = Profile::LatencyLow;
    let (mut service, _receiver, link_id, link_event_tx, mut service_events, mut transport_rx) =
        established_outgoing_service_with_transport(profile, 0xAF, 16);
    let (_source_tx, source_rx) = mpsc::channel(1);
    let (sink_tx, _sink_rx) = mpsc::channel(1);

    service.start_opus_stream(profile, source_rx).await.unwrap();
    assert_eq!(
        service_events.recv().await.unwrap(),
        TelephonyServiceEvent::OpusTransmitStreamStarted { link_id, profile }
    );
    service.start_opus_receive_stream(sink_tx).await.unwrap();
    assert_eq!(
        service_events.recv().await.unwrap(),
        TelephonyServiceEvent::OpusReceiveStreamStarted { link_id, profile }
    );

    link_event_tx
        .try_send(DestinationEvent::LinkClosed { link_id })
        .unwrap();
    assert!(service.drive_ready().await);

    assert_deregistered_link(&mut transport_rx, link_id);
    assert!(matches!(
        service_events.recv().await.unwrap(),
        TelephonyServiceEvent::Drive(_)
    ));
    assert_eq!(
        service_events.recv().await.unwrap(),
        TelephonyServiceEvent::CallTerminated {
            link_id,
            reason: None,
        }
    );
    assert_eq!(
        service_events.recv().await.unwrap(),
        TelephonyServiceEvent::OpusTransmitStreamStopped {
            link_id,
            profile,
            reason: OpusTransmitStreamStopReason::CallEnded,
        }
    );
    assert_eq!(
        service_events.recv().await.unwrap(),
        TelephonyServiceEvent::OpusReceiveStreamStopped {
            link_id,
            profile,
            reason: OpusReceiveStreamStopReason::CallEnded,
        }
    );
    assert_eq!(
        service_events.recv().await.unwrap(),
        TelephonyServiceEvent::Snapshot(TelephonyRuntimeSnapshot {
            external_busy: false,
            pending_link_count: 0,
            active_call: None,
        })
    );
    assert!(service.media.opus_transmit_stream.is_none());
    assert!(service.media.opus_receive_stream.is_none());
}

#[tokio::test]
async fn telephony_service_stops_media_streams_on_established_profile_switch() {
    let old_profile = Profile::LatencyLow;
    let new_profile = Profile::QualityMedium;
    let (mut service, receiver, link_id, link_event_tx, mut service_events, _transport_rx) =
        established_outgoing_service_with_transport(old_profile, 0xB0, 16);
    let (_source_tx, source_rx) = mpsc::channel(1);
    let (sink_tx, _sink_rx) = mpsc::channel(1);

    service
        .start_opus_stream(old_profile, source_rx)
        .await
        .unwrap();
    assert_eq!(
        service_events.recv().await.unwrap(),
        TelephonyServiceEvent::OpusTransmitStreamStarted {
            link_id,
            profile: old_profile,
        }
    );
    service.start_opus_receive_stream(sink_tx).await.unwrap();
    assert_eq!(
        service_events.recv().await.unwrap(),
        TelephonyServiceEvent::OpusReceiveStreamStarted {
            link_id,
            profile: old_profile,
        }
    );

    let plaintext = packet([Signal::from(new_profile)]);
    let encrypted = receiver.encrypt(&plaintext).unwrap();
    link_event_tx
        .try_send(DestinationEvent::InboundPacket {
            interface_owner: None,
            raw: Bytes::from(link_data_packet(
                link_id,
                rns_wire::context::PacketContext::None,
                &encrypted,
            )),
            interface_id: 1,
            metrics: PacketMetrics::default(),
        })
        .unwrap();
    assert!(service.drive_ready().await);

    assert!(matches!(
        service_events.recv().await.unwrap(),
        TelephonyServiceEvent::Drive(_)
    ));
    assert_eq!(
        service_events.recv().await.unwrap(),
        TelephonyServiceEvent::OpusTransmitStreamStopped {
            link_id,
            profile: old_profile,
            reason: OpusTransmitStreamStopReason::ProfileChanged,
        }
    );
    assert_eq!(
        service_events.recv().await.unwrap(),
        TelephonyServiceEvent::OpusReceiveStreamStopped {
            link_id,
            profile: old_profile,
            reason: OpusReceiveStreamStopReason::ProfileChanged,
        }
    );
    assert_eq!(
        service_events.recv().await.unwrap(),
        TelephonyServiceEvent::Snapshot(TelephonyRuntimeSnapshot {
            external_busy: false,
            pending_link_count: 0,
            active_call: Some(ActiveCallSnapshot {
                link_id,
                role: CallRole::Outgoing,
                status: SignallingStatus::Established,
                profile: Some(new_profile),
                remote_identity: identity(0xB0),
                mode: Some(CallMode::FullDuplex),
                answered: false,
                transmit_squelched: false,
            }),
        })
    );
    assert!(service.media.opus_transmit_stream.is_none());
    assert!(service.media.opus_receive_stream.is_none());
}

#[tokio::test]
async fn telephony_service_soaks_bidirectional_opus_stream_loop() {
    let profile = Profile::LatencyLow;
    let (mut service, receiver, link_id, link_event_tx, mut service_events, mut transport_rx) =
        established_outgoing_service_with_transport(profile, 0xAE, 128);
    service.config.media_frames_per_tick = 5;

    let (source_tx, source_rx) = mpsc::channel(16);
    for _ in 0..12 {
        source_tx
            .try_send(synthetic_frame_for_profile(profile))
            .unwrap();
    }
    drop(source_tx);
    let (sink_tx, mut sink_rx) = mpsc::channel(8);
    service.start_opus_stream(profile, source_rx).await.unwrap();
    service.start_opus_receive_stream(sink_tx).await.unwrap();
    assert_eq!(collect_ready_service_events(&mut service_events).len(), 2);

    let mut remote_encoder = OpusEncoderState::new(profile).unwrap();
    let mut outbound_decoder = OpusDecoderState::new(profile).unwrap();
    let mut media_sent_frames = 0;
    let mut delivered_receive_frames = 0;
    let mut decoded_events = 0;
    let mut transmit_stream_stopped = false;

    for expected_outbound_frames in [5, 5, 2] {
        queue_inbound_opus_frame(
            &link_event_tx,
            &receiver,
            link_id,
            &mut remote_encoder,
            synthetic_frame_for_profile(profile),
        );
        assert!(service.drive_ready().await);
        assert!(service.pump_opus_stream().await);

        for _ in 0..expected_outbound_frames {
            let (header, encrypted) = take_outbound(&mut transport_rx);
            assert_eq!(header.destination_hash, link_id);
            assert_eq!(header.context, rns_wire::context::PacketContext::None);
            let plaintext = receiver.decrypt(&encrypted).unwrap();
            let packet = LxstPacket::decode(&plaintext).unwrap();
            assert_eq!(packet.frames.len(), 1);
            assert_eq!(packet.frames[0].codec, CodecKind::Opus);
            let decoded = outbound_decoder.decode_frame(&packet.frames[0]).unwrap();
            assert_eq!(decoded.channels, profile.channels());
            assert_eq!(decoded.sample_frames(), profile.sample_frames_per_packet());
        }

        for event in collect_ready_service_events(&mut service_events) {
            match event {
                TelephonyServiceEvent::MediaSent { frames, .. } => {
                    media_sent_frames += frames;
                }
                TelephonyServiceEvent::OpusFramesReceived { frames, .. } => {
                    decoded_events += frames.len();
                }
                TelephonyServiceEvent::OpusReceiveStreamFrames {
                    frames, dropped, ..
                } => {
                    delivered_receive_frames += frames;
                    assert_eq!(dropped, 0);
                }
                TelephonyServiceEvent::OpusTransmitStreamStopped {
                    reason: OpusTransmitStreamStopReason::SourceClosed,
                    ..
                } => {
                    transmit_stream_stopped = true;
                }
                _ => {}
            }
        }
    }

    assert_eq!(media_sent_frames, 12);
    assert_eq!(decoded_events, 3);
    assert_eq!(delivered_receive_frames, 3);
    assert!(transmit_stream_stopped);
    for _ in 0..3 {
        let frame = sink_rx.try_recv().unwrap();
        assert_eq!(frame.channels, profile.channels());
        assert_eq!(frame.sample_frames(), profile.sample_frames_per_packet());
    }
    assert!(matches!(
        transport_rx.try_recv(),
        Err(mpsc::error::TryRecvError::Empty)
    ));
}

#[test]
fn outgoing_authenticated_proof_retires_attempt_when_handshake_queue_is_full() {
    for free_slots in [0, 1] {
        let local_identity = Identity::new();
        let remote_identity = Identity::new();
        let destination_hash = telephony_destination_hash(&remote_identity.hash);
        let (transport_tx, mut transport_rx) = mpsc::channel(8);
        let mut endpoint = TelephonyRnsEndpoint::register(transport_tx, &local_identity).unwrap();
        transport_rx.try_recv().unwrap();
        let (link, request_data) = Link::new_initiator(destination_hash, 1);
        let link_id = link.link_id;
        let (_, proof_data) = Link::new_responder(
            &request_data,
            &remote_identity.get_signing_key().unwrap(),
            destination_hash,
            1,
        )
        .unwrap();
        let (_event_tx, event_rx) = mpsc::channel(4);
        endpoint.outgoing_attempts.insert(
            link_id,
            OutgoingLinkAttempt {
                dispatch_result: None,
                link,
                remote_public_key: remote_identity.get_public_key(),
                event_rx,
            },
        );
        for _ in 0..8 - free_slots {
            endpoint
                .transport_tx
                .try_send(TransportMessage::Shutdown)
                .unwrap();
        }

        let event = |proof: &[u8]| DestinationEvent::InboundPacket {
            interface_owner: None,
            raw: Bytes::from(link_proof_packet(link_id, proof)),
            interface_id: 7,
            metrics: PacketMetrics::default(),
        };
        let mut invalid_proof = proof_data.clone();
        invalid_proof[0] ^= 1;
        assert_eq!(
            endpoint
                .handle_outgoing_attempt_event(link_id, event(&invalid_proof))
                .unwrap(),
            None
        );
        assert_eq!(
            endpoint.outgoing_attempts[&link_id].link.state,
            LinkState::Pending
        );
        assert!(endpoint.pending_outgoing_events.is_empty());

        assert!(matches!(
            endpoint.handle_outgoing_attempt_event(link_id, event(&proof_data)),
            Err(Error::TransportFull)
        ));
        assert!(!endpoint.outgoing_attempts.contains_key(&link_id));
        assert!(!endpoint.outgoing_links.contains_key(&link_id));
        assert_eq!(endpoint.pending_outgoing_events.len(), 1);

        let mut unbinds = 0;
        let mut deregistrations = 0;
        while let Ok(message) = transport_rx.try_recv() {
            match message {
                TransportMessage::Shutdown => (),
                TransportMessage::UnbindLinkEndpoint {
                    link_id: closed_id, ..
                } => {
                    assert_eq!(closed_id, link_id);
                    unbinds += 1;
                }
                other => panic!("unexpected partial handshake: {other:?}"),
            }
        }
        endpoint.flush_outgoing_cleanup();
        while let Ok(message) = transport_rx.try_recv() {
            match message {
                TransportMessage::UnbindLinkEndpoint {
                    link_id: closed_id, ..
                } => {
                    assert_eq!(closed_id, link_id);
                    unbinds += 1;
                }
                TransportMessage::DeregisterDestination { hash } => {
                    assert_eq!(hash, link_id);
                    deregistrations += 1;
                }
                other => panic!("unexpected cleanup: {other:?}"),
            }
        }
        assert_eq!(unbinds, 1);
        assert_eq!(deregistrations, 1);
        assert!(endpoint.pending_outgoing_cleanup.is_empty());
        assert_eq!(
            endpoint.try_recv_link_event().unwrap(),
            Some(TelephonyLinkEvent::LinkClosed { link_id })
        );
        assert_eq!(endpoint.try_recv_link_event().unwrap(), None);
    }
}

#[test]
fn outgoing_authenticated_proof_retires_attempt_when_transport_closes() {
    let local_identity = Identity::new();
    let remote_identity = Identity::new();
    let destination_hash = telephony_destination_hash(&remote_identity.hash);
    let (transport_tx, transport_rx) = mpsc::channel(8);
    let mut endpoint = TelephonyRnsEndpoint::register(transport_tx, &local_identity).unwrap();
    let (link, request_data) = Link::new_initiator(destination_hash, 1);
    let link_id = link.link_id;
    let (_, proof_data) = Link::new_responder(
        &request_data,
        &remote_identity.get_signing_key().unwrap(),
        destination_hash,
        1,
    )
    .unwrap();
    let (_event_tx, event_rx) = mpsc::channel(4);
    endpoint.outgoing_attempts.insert(
        link_id,
        OutgoingLinkAttempt {
            dispatch_result: None,
            link,
            remote_public_key: remote_identity.get_public_key(),
            event_rx,
        },
    );
    drop(transport_rx);
    assert!(matches!(
        endpoint.handle_outgoing_attempt_event(
            link_id,
            DestinationEvent::InboundPacket {
                interface_owner: None,
                raw: Bytes::from(link_proof_packet(link_id, &proof_data)),
                interface_id: 7,
                metrics: PacketMetrics::default(),
            },
        ),
        Err(Error::TransportClosed)
    ));
    assert!(!endpoint.outgoing_attempts.contains_key(&link_id));
    assert!(!endpoint.outgoing_links.contains_key(&link_id));
    assert!(endpoint.pending_outgoing_cleanup.is_empty());
    assert_eq!(
        endpoint.try_recv_link_event().unwrap(),
        Some(TelephonyLinkEvent::LinkClosed { link_id })
    );
    assert_eq!(endpoint.try_recv_link_event().unwrap(), None);
}

#[tokio::test]
async fn outgoing_link_attempt_promotes_after_proof_and_drives_available_signal() {
    let local_identity = Identity::new();
    let remote_identity = Identity::new();
    let remote_signing_key = remote_identity.get_signing_key().unwrap();
    let remote_public_key = remote_identity.get_public_key();
    let remote_hash = remote_identity.hash;
    let destination_hash = telephony_destination_hash(&remote_hash);

    let (transport_tx, mut transport_rx) = mpsc::channel(8);
    let mut endpoint = TelephonyRnsEndpoint::register(transport_tx, &local_identity).unwrap();
    let _listener_registration = transport_rx.try_recv().unwrap();
    let mut core = TelephonyRuntimeCore::new();

    let call = endpoint.begin_outgoing_link_with_remote_pubkey(
        &mut core,
        remote_hash,
        remote_public_key,
        Some(Profile::LatencyLow),
        1,
    );
    let (link_id, ()) = tokio::join!(
        call,
        answer_no_link_cost(&mut transport_rx, destination_hash)
    );
    let link_id = link_id.unwrap();

    let register_link = transport_rx.try_recv().unwrap();
    let TransportMessage::RegisterDestination {
        hash: registered_link_id,
        delivery_tx: Some(link_event_tx),
        ..
    } = register_link
    else {
        panic!("expected link RegisterDestination, got {register_link:?}");
    };
    assert_eq!(registered_link_id, link_id);

    let (request_header, request_data) = take_outbound(&mut transport_rx);
    assert_eq!(request_header.destination_hash, destination_hash);
    assert_eq!(
        request_header.flags.packet_type,
        rns_wire::flags::PacketType::LinkRequest
    );

    let (mut responder, proof_data) =
        Link::new_responder(&request_data, &remote_signing_key, destination_hash, 1).unwrap();
    let mut invalid_proof_data = proof_data.clone();
    *invalid_proof_data.last_mut().unwrap() ^= 0x01;
    link_event_tx
        .try_send(DestinationEvent::InboundPacket {
            interface_owner: None,
            raw: Bytes::from(link_proof_packet(link_id, &invalid_proof_data)),
            interface_id: 7,
            metrics: PacketMetrics {
                rssi: Some(-12.0),
                snr: Some(30.0),
                q: Some(99.0),
            },
        })
        .unwrap();

    assert_eq!(endpoint.try_recv_link_event().unwrap(), None);
    let pending = &endpoint.outgoing_attempts[&link_id].link;
    assert_eq!(pending.state, rns_link::link::LinkState::Pending);
    assert_eq!(pending.get_rssi(), None);
    assert!(matches!(
        transport_rx.try_recv(),
        Err(mpsc::error::TryRecvError::Empty)
    ));

    link_event_tx
        .try_send(DestinationEvent::InboundPacket {
            interface_owner: None,
            raw: Bytes::from(link_proof_packet(link_id, &proof_data)),
            interface_id: 1,
            metrics: PacketMetrics::default(),
        })
        .unwrap();

    let driven = endpoint.try_drive_once(&mut core).unwrap().unwrap();
    assert_eq!(driven.step.commands, Vec::new());
    assert_eq!(driven.effects, Vec::new());
    assert!(endpoint.outgoing_attempts.is_empty());
    assert!(endpoint.outgoing_links.contains_key(&link_id));

    let bind = transport_rx.try_recv().unwrap();
    let TransportMessage::BindLinkEndpoint {
        binding,
        lifecycle_tx,
        result_tx,
    } = bind
    else {
        panic!("expected initiator endpoint binding, got {bind:?}");
    };
    assert_eq!(binding.link_id, link_id);
    assert_eq!(binding.interface_id, 1);
    assert_eq!(binding.role, LinkEndpointRole::Initiator);
    result_tx.send(LinkEndpointBindResult::Bound).unwrap();
    let _initiator_lifecycle_tx = lifecycle_tx;

    let (rtt_header, rtt_data) = take_outbound(&mut transport_rx);
    assert_eq!(rtt_header.context, rns_wire::context::PacketContext::Lrrtt);
    responder.receive_rtt_packet(&rtt_data).unwrap();

    link_event_tx
        .try_send(DestinationEvent::InboundPacket {
            interface_owner: None,
            raw: Bytes::from(link_data_packet(
                link_id,
                rns_wire::context::PacketContext::Keepalive,
                &[rns_link::constants::KEEPALIVE_RESPONSE],
            )),
            interface_id: 1,
            metrics: PacketMetrics::default(),
        })
        .unwrap();
    assert!(endpoint.try_drive_once(&mut core).unwrap().is_none());

    let available = signalling_packet(Signal::from(SignallingStatus::Available))
        .encode()
        .unwrap();
    let encrypted_available = responder.encrypt(&available).unwrap();
    link_event_tx
        .try_send(DestinationEvent::InboundPacket {
            interface_owner: None,
            raw: Bytes::from(link_data_packet(
                link_id,
                rns_wire::context::PacketContext::None,
                &encrypted_available,
            )),
            interface_id: 1,
            metrics: PacketMetrics::default(),
        })
        .unwrap();

    let driven = endpoint.try_drive_once(&mut core).unwrap().unwrap();
    assert_eq!(
        driven.step.commands,
        vec![TelephonyCommand::IdentifyLocalIdentity { link_id }]
    );
    assert_eq!(
        driven.effects,
        vec![TelephonyCommandEffect::QueuedLinkPacket {
            link_id,
            kind: QueuedLinkPacketKind::LinkIdentify,
        }]
    );

    let (identify_header, identify_data) = take_outbound(&mut transport_rx);
    assert_eq!(
        identify_header.context,
        rns_wire::context::PacketContext::LinkIdentify
    );
    assert_eq!(
        responder.handle_identification(&identify_data).unwrap(),
        local_identity.get_public_key()
    );

    let close_data = responder.teardown(CloseReason::DestinationClosed).unwrap();
    link_event_tx
        .try_send(DestinationEvent::InboundPacket {
            interface_owner: None,
            raw: Bytes::from(link_data_packet(
                link_id,
                rns_wire::context::PacketContext::LinkClose,
                &close_data,
            )),
            interface_id: 1,
            metrics: PacketMetrics::default(),
        })
        .unwrap();

    let driven = endpoint.try_drive_once(&mut core).unwrap().unwrap();
    assert_eq!(
        driven.step.commands,
        vec![
            TelephonyCommand::StopAudioPipelines { link_id },
            TelephonyCommand::CallTerminated {
                link_id,
                reason: None,
            },
        ]
    );
    assert_eq!(driven.effects, vec![TelephonyCommandEffect::Noop; 2]);
    assert!(endpoint.outgoing_links.is_empty());

    assert_deregistered_link(&mut transport_rx, link_id);
}

#[test]
fn execute_send_signal_queues_lxst_link_packet() {
    let (mut sender, receiver) = active_link_pair();
    let link_id = sender.link_id;
    let identity = Identity::new();
    let (tx, mut rx) = mpsc::channel(1);

    assert_eq!(
        execute_command_with_link(
            &tx,
            &identity.get_public_key(),
            &identity,
            &mut sender,
            &TelephonyCommand::SendSignal {
                link_id,
                signal: Signal::from(SignallingStatus::Available),
            },
        )
        .unwrap(),
        TelephonyCommandEffect::QueuedLinkPacket {
            link_id,
            kind: QueuedLinkPacketKind::LxstData,
        }
    );

    let (header, encrypted) = take_outbound(&mut rx);
    assert_eq!(header.context, rns_wire::context::PacketContext::None);
    assert_eq!(header.destination_hash, link_id);
    let plaintext = receiver.decrypt(&encrypted).unwrap();
    assert_eq!(
        LxstPacket::decode(&plaintext).unwrap().signals,
        vec![Signal::from(SignallingStatus::Available)]
    );
}

#[test]
fn execute_identify_queues_verifiable_link_identify_packet() {
    let (mut sender, mut receiver) = active_link_pair();
    let link_id = sender.link_id;
    let identity = Identity::new();
    let (tx, mut rx) = mpsc::channel(1);

    assert_eq!(
        execute_command_with_link(
            &tx,
            &identity.get_public_key(),
            &identity,
            &mut sender,
            &TelephonyCommand::IdentifyLocalIdentity { link_id },
        )
        .unwrap(),
        TelephonyCommandEffect::QueuedLinkPacket {
            link_id,
            kind: QueuedLinkPacketKind::LinkIdentify,
        }
    );

    let (header, encrypted) = take_outbound(&mut rx);
    assert_eq!(
        header.context,
        rns_wire::context::PacketContext::LinkIdentify
    );
    assert_eq!(
        receiver.handle_identification(&encrypted).unwrap(),
        identity.get_public_key()
    );
}

#[test]
fn execute_identify_fails_closed_without_signer() {
    let (mut sender, _receiver) = active_link_pair();
    let link_id = sender.link_id;
    let identity = Identity::new();
    let public_only = Identity::from_public_key(&identity.get_public_key()).unwrap();
    let (tx, mut rx) = mpsc::channel(1);

    assert!(matches!(
        execute_command_with_link(
            &tx,
            &public_only.get_public_key(),
            &public_only,
            &mut sender,
            &TelephonyCommand::IdentifyLocalIdentity { link_id },
        ),
        Err(Error::LinkOperation(_))
    ));
    assert!(rx.try_recv().is_err());
}

#[test]
fn execute_teardown_queues_link_close_packet() {
    let (mut sender, mut receiver) = active_link_pair();
    let link_id = sender.link_id;
    let identity = Identity::new();
    let (tx, mut rx) = mpsc::channel(1);

    assert_eq!(
        execute_command_with_link(
            &tx,
            &identity.get_public_key(),
            &identity,
            &mut sender,
            &TelephonyCommand::TeardownLink { link_id },
        )
        .unwrap(),
        TelephonyCommandEffect::QueuedLinkPacket {
            link_id,
            kind: QueuedLinkPacketKind::LinkClose,
        }
    );
    assert_eq!(sender.state, LinkState::Closed);

    let (header, encrypted) = take_outbound(&mut rx);
    assert_eq!(header.context, rns_wire::context::PacketContext::LinkClose);
    assert!(receiver.receive_teardown(&encrypted));
    assert_eq!(receiver.state, LinkState::Closed);
}

#[test]
fn outgoing_link_ignores_unauthenticated_remote_close() {
    let (sender, _receiver) = active_link_pair();
    let link_id = sender.link_id;
    let local_identity = Identity::new();
    let (transport_tx, mut transport_rx) = mpsc::channel(4);
    let mut endpoint = TelephonyRnsEndpoint::register(transport_tx, &local_identity).unwrap();
    let _listener_registration = transport_rx.try_recv().unwrap();
    let (event_tx, event_rx) = mpsc::channel(1);
    endpoint.outgoing_links.insert(
        link_id,
        OutgoingLinkState {
            link: sender,
            event_rx,
            endpoint: None,
        },
    );

    event_tx
        .try_send(DestinationEvent::InboundPacket {
            interface_owner: None,
            raw: Bytes::from(link_data_packet(
                link_id,
                rns_wire::context::PacketContext::LinkClose,
                &[0xA5; 16],
            )),
            interface_id: 1,
            metrics: PacketMetrics::default(),
        })
        .unwrap();

    assert!(endpoint.try_recv_link_event().unwrap().is_none());
    let state = endpoint.outgoing_links.get(&link_id).unwrap();
    assert_eq!(state.link.state, LinkState::Active);
    assert!(matches!(
        transport_rx.try_recv(),
        Err(mpsc::error::TryRecvError::Empty)
    ));
}

#[test]
fn outgoing_link_closes_on_authenticated_remote_close() {
    let (sender, mut receiver) = active_link_pair();
    let link_id = sender.link_id;
    let local_identity = Identity::new();
    let (transport_tx, mut transport_rx) = mpsc::channel(4);
    let mut endpoint = TelephonyRnsEndpoint::register(transport_tx, &local_identity).unwrap();
    let _listener_registration = transport_rx.try_recv().unwrap();
    let (event_tx, event_rx) = mpsc::channel(1);
    endpoint.outgoing_links.insert(
        link_id,
        OutgoingLinkState {
            link: sender,
            event_rx,
            endpoint: None,
        },
    );
    let close_data = receiver.teardown(CloseReason::DestinationClosed).unwrap();

    event_tx
        .try_send(DestinationEvent::InboundPacket {
            interface_owner: None,
            raw: Bytes::from(link_data_packet(
                link_id,
                rns_wire::context::PacketContext::LinkClose,
                &close_data,
            )),
            interface_id: 1,
            metrics: PacketMetrics::default(),
        })
        .unwrap();

    assert_eq!(
        endpoint.try_recv_link_event().unwrap(),
        Some(TelephonyLinkEvent::LinkClosed { link_id })
    );
    assert!(endpoint.outgoing_links.is_empty());
    assert_deregistered_link(&mut transport_rx, link_id);
}

#[test]
fn outgoing_active_transport_close_deregisters_link_destination() {
    let (sender, _receiver) = active_link_pair();
    let link_id = sender.link_id;
    let local_identity = Identity::new();
    let (transport_tx, mut transport_rx) = mpsc::channel(4);
    let mut endpoint = TelephonyRnsEndpoint::register(transport_tx, &local_identity).unwrap();
    let _listener_registration = transport_rx.try_recv().unwrap();
    let (event_tx, event_rx) = mpsc::channel(1);
    endpoint.outgoing_links.insert(
        link_id,
        OutgoingLinkState {
            link: sender,
            event_rx,
            endpoint: None,
        },
    );

    event_tx
        .try_send(DestinationEvent::LinkClosed { link_id })
        .unwrap();

    assert_eq!(
        endpoint.try_recv_link_event().unwrap(),
        Some(TelephonyLinkEvent::LinkClosed { link_id })
    );
    assert!(endpoint.outgoing_links.is_empty());
    assert_deregistered_link(&mut transport_rx, link_id);
}

#[test]
fn outgoing_attempt_transport_close_deregisters_link_destination() {
    let local_identity = Identity::new();
    let remote_identity = Identity::new();
    let (transport_tx, mut transport_rx) = mpsc::channel(4);
    let mut endpoint = TelephonyRnsEndpoint::register(transport_tx, &local_identity).unwrap();
    let _listener_registration = transport_rx.try_recv().unwrap();
    let (event_tx, event_rx) = mpsc::channel(1);
    let (link, _request_data) = Link::new_initiator(link(0xA4), 1);
    let link_id = link.link_id;
    endpoint.outgoing_attempts.insert(
        link_id,
        OutgoingLinkAttempt {
            dispatch_result: None,
            link,
            remote_public_key: remote_identity.get_public_key(),
            event_rx,
        },
    );

    event_tx
        .try_send(DestinationEvent::LinkClosed { link_id })
        .unwrap();

    assert_eq!(
        endpoint.try_recv_link_event().unwrap(),
        Some(TelephonyLinkEvent::LinkClosed { link_id })
    );
    assert!(endpoint.outgoing_attempts.is_empty());
    assert_deregistered_link(&mut transport_rx, link_id);
}

#[test]
fn outgoing_attempt_ignores_shared_instance_announce_request() {
    let local_identity = Identity::new();
    let remote_identity = Identity::new();
    let (transport_tx, mut transport_rx) = mpsc::channel(4);
    let mut endpoint = TelephonyRnsEndpoint::register(transport_tx, &local_identity).unwrap();
    let _listener_registration = transport_rx.try_recv().unwrap();
    let (event_tx, event_rx) = mpsc::channel(1);
    let (link, _request_data) = Link::new_initiator(link(0xA6), 1);
    let link_id = link.link_id;
    endpoint.outgoing_attempts.insert(
        link_id,
        OutgoingLinkAttempt {
            dispatch_result: None,
            link,
            remote_public_key: remote_identity.get_public_key(),
            event_rx,
        },
    );

    event_tx
        .try_send(DestinationEvent::AnnounceRequested(
            rns_transport::link_messages::AnnounceRequest::normal(
                TELEPHONY_DESTINATION_NAME.to_string(),
            ),
        ))
        .unwrap();

    assert_eq!(endpoint.try_recv_link_event().unwrap(), None);
    assert!(endpoint.outgoing_attempts.contains_key(&link_id));
    assert!(transport_rx.try_recv().is_err());
}

#[test]
fn outgoing_active_ignores_broadcast_delivery_proof() {
    let (sender, _receiver) = active_link_pair();
    let link_id = sender.link_id;
    let local_identity = Identity::new();
    let (transport_tx, mut transport_rx) = mpsc::channel(4);
    let mut endpoint = TelephonyRnsEndpoint::register(transport_tx, &local_identity).unwrap();
    let _listener_registration = transport_rx.try_recv().unwrap();
    let (event_tx, event_rx) = mpsc::channel(1);
    endpoint.outgoing_links.insert(
        link_id,
        OutgoingLinkState {
            link: sender,
            event_rx,
            endpoint: None,
        },
    );

    event_tx
        .try_send(DestinationEvent::DeliveryProof {
            msg_id: "lxmf-proof".to_string(),
            rtt: None,
        })
        .unwrap();

    assert_eq!(endpoint.try_recv_link_event().unwrap(), None);
    assert!(endpoint.outgoing_links.contains_key(&link_id));
    assert!(transport_rx.try_recv().is_err());
}

#[test]
fn outgoing_active_ignores_inbound_link_request_event() {
    let (sender, _receiver) = active_link_pair();
    let link_id = sender.link_id;
    let local_identity = Identity::new();
    let (transport_tx, mut transport_rx) = mpsc::channel(4);
    let mut endpoint = TelephonyRnsEndpoint::register(transport_tx, &local_identity).unwrap();
    let _listener_registration = transport_rx.try_recv().unwrap();
    let (event_tx, event_rx) = mpsc::channel(1);
    endpoint.outgoing_links.insert(
        link_id,
        OutgoingLinkState {
            link: sender,
            event_rx,
            endpoint: None,
        },
    );

    event_tx
        .try_send(DestinationEvent::LinkRequest {
            interface_owner: None,
            raw: Bytes::from_static(&[0x01, 0x02, 0x03]),
            interface_id: 1,
            metrics: PacketMetrics::default(),
        })
        .unwrap();

    assert_eq!(endpoint.try_recv_link_event().unwrap(), None);
    assert!(endpoint.outgoing_links.contains_key(&link_id));
    assert!(transport_rx.try_recv().is_err());
}

#[test]
fn outgoing_active_ignores_packet_for_other_destination() {
    let (sender, _receiver) = active_link_pair();
    let link_id = sender.link_id;
    let local_identity = Identity::new();
    let (transport_tx, mut transport_rx) = mpsc::channel(4);
    let mut endpoint = TelephonyRnsEndpoint::register(transport_tx, &local_identity).unwrap();
    let _listener_registration = transport_rx.try_recv().unwrap();
    let (event_tx, event_rx) = mpsc::channel(1);
    endpoint.outgoing_links.insert(
        link_id,
        OutgoingLinkState {
            link: sender,
            event_rx,
            endpoint: None,
        },
    );

    event_tx
        .try_send(DestinationEvent::InboundPacket {
            interface_owner: None,
            raw: Bytes::from(link_data_packet(
                link(0xE7),
                rns_wire::context::PacketContext::None,
                &[0x99],
            )),
            interface_id: 1,
            metrics: PacketMetrics::default(),
        })
        .unwrap();

    assert_eq!(endpoint.try_recv_link_event().unwrap(), None);
    assert!(endpoint.outgoing_links.contains_key(&link_id));
    assert!(transport_rx.try_recv().is_err());
}

#[test]
fn endpoint_teardown_of_outgoing_link_defers_deregister_until_final_drain() {
    let (sender, _receiver) = active_link_pair();
    let link_id = sender.link_id;
    let local_identity = Identity::new();
    let (transport_tx, mut transport_rx) = mpsc::channel(4);
    let mut endpoint = TelephonyRnsEndpoint::register(transport_tx, &local_identity).unwrap();
    let _listener_registration = transport_rx.try_recv().unwrap();
    let (_event_tx, event_rx) = mpsc::channel(1);
    endpoint.outgoing_links.insert(
        link_id,
        OutgoingLinkState {
            link: sender,
            event_rx,
            endpoint: None,
        },
    );

    assert_eq!(
        endpoint
            .execute_command(&TelephonyCommand::TeardownLink { link_id })
            .unwrap(),
        TelephonyCommandEffect::QueuedLinkPacket {
            link_id,
            kind: QueuedLinkPacketKind::LinkClose,
        }
    );
    assert!(endpoint.outgoing_links.is_empty());

    let (close_header, close_data) = take_outbound(&mut transport_rx);
    assert_eq!(
        close_header.context,
        rns_wire::context::PacketContext::LinkClose
    );
    assert!(!close_data.is_empty());

    assert!(transport_rx.try_recv().is_err());
}

#[test]
fn endpoint_teardown_of_outgoing_attempt_deregisters_link_destination() {
    let local_identity = Identity::new();
    let remote_identity = Identity::new();
    let (transport_tx, mut transport_rx) = mpsc::channel(4);
    let mut endpoint = TelephonyRnsEndpoint::register(transport_tx, &local_identity).unwrap();
    let _listener_registration = transport_rx.try_recv().unwrap();
    let (_event_tx, event_rx) = mpsc::channel(1);
    let (link, _request_data) = Link::new_initiator(link(0xA8), 1);
    let link_id = link.link_id;
    endpoint.outgoing_attempts.insert(
        link_id,
        OutgoingLinkAttempt {
            dispatch_result: None,
            link,
            remote_public_key: remote_identity.get_public_key(),
            event_rx,
        },
    );

    assert_eq!(
        endpoint
            .execute_command(&TelephonyCommand::TeardownLink { link_id })
            .unwrap(),
        TelephonyCommandEffect::Noop
    );
    assert!(endpoint.outgoing_attempts.is_empty());
    assert_deregistered_link(&mut transport_rx, link_id);
}

#[test]
fn rns_endpoint_requests_path_to_outgoing_telephony_destination() {
    let local_identity = Identity::new();
    let remote = identity(0x81);
    let (transport_tx, mut transport_rx) = mpsc::channel(2);
    let endpoint = TelephonyRnsEndpoint::register(transport_tx, &local_identity).unwrap();
    let _registered = transport_rx.try_recv().unwrap();

    endpoint.request_path_to_identity(&remote).unwrap();
    let requested = transport_rx.try_recv().unwrap();
    let TransportMessage::RequestPath { destination_hash } = requested else {
        panic!("expected RequestPath, got {requested:?}");
    };

    assert_eq!(destination_hash, telephony_destination_hash(&remote));
}

#[test]
fn rns_endpoint_deregisters_telephony_destination_on_teardown() {
    let identity = Identity::new();
    let (transport_tx, mut transport_rx) = mpsc::channel(2);
    let endpoint = TelephonyRnsEndpoint::register(transport_tx, &identity).unwrap();
    let _registered = transport_rx.try_recv().unwrap();

    endpoint.deregister_destination().unwrap();
    let deregistered = transport_rx.try_recv().unwrap();
    let TransportMessage::DeregisterDestination { hash } = deregistered else {
        panic!("expected DeregisterDestination, got {deregistered:?}");
    };

    assert_eq!(hash, endpoint.destination_hash);
}

#[test]
fn rns_endpoint_reports_transport_backpressure() {
    let identity = Identity::new();
    let (transport_tx, _transport_rx) = mpsc::channel(1);
    transport_tx
        .try_send(TransportMessage::Shutdown)
        .expect("pre-fill transport queue");

    assert!(matches!(
        TelephonyRnsEndpoint::register(transport_tx, &identity),
        Err(Error::TransportFull)
    ));
}

#[test]
fn pinned_outgoing_link_rejects_wrong_interface_before_crypto_or_accounting() {
    let (sender, receiver) = active_link_pair();
    let link_id = sender.link_id;
    let local_identity = Identity::new();
    let (transport_tx, mut transport_rx) = mpsc::channel(8);
    let mut endpoint = TelephonyRnsEndpoint::register(transport_tx, &local_identity).unwrap();
    let _registration = transport_rx.try_recv().unwrap();
    let (event_tx, event_rx) = mpsc::channel(4);
    let (bind_result_tx, bind_result_rx) = oneshot::channel();
    bind_result_tx.send(LinkEndpointBindResult::Bound).unwrap();
    let (lifecycle_tx, lifecycle_rx) = mpsc::unbounded_channel();
    endpoint.outgoing_links.insert(
        link_id,
        OutgoingLinkState {
            link: sender,
            event_rx,
            endpoint: Some(OutgoingEndpointState {
                interface_owner: None,
                attached_interface: 7,
                bind_result_rx: Some(bind_result_rx),
                lifecycle_rx,
            }),
        },
    );

    let plaintext = signalling_packet(Signal::from(SignallingStatus::Available))
        .encode()
        .unwrap();
    let encrypted = receiver.encrypt(&plaintext).unwrap();
    let raw = Bytes::from(link_data_packet(
        link_id,
        rns_wire::context::PacketContext::None,
        &encrypted,
    ));
    event_tx
        .try_send(DestinationEvent::InboundPacket {
            interface_owner: None,
            raw: raw.clone(),
            interface_id: 8,
            metrics: PacketMetrics {
                rssi: Some(-42.0),
                snr: Some(9.0),
                q: Some(75.0),
            },
        })
        .unwrap();

    assert_eq!(endpoint.try_recv_link_event().unwrap(), None);
    let link = &endpoint.outgoing_links[&link_id].link;
    assert_eq!(link.traffic_stats(), (0, 0, 0, 0));
    assert_eq!(link.get_rssi(), None);

    event_tx
        .try_send(DestinationEvent::InboundPacket {
            interface_owner: None,
            raw,
            interface_id: 7,
            metrics: PacketMetrics::default(),
        })
        .unwrap();
    assert_eq!(
        endpoint.try_recv_link_event().unwrap(),
        Some(TelephonyLinkEvent::LinkPacket { link_id, plaintext })
    );
    let link = &endpoint.outgoing_links[&link_id].link;
    assert_eq!(link.rx_count, 1);
    assert!(link.rx_bytes > 0);
    drop(lifecycle_tx);
}

#[test]
fn initiator_interface_loss_closes_exact_call_once() {
    let (sender, _receiver) = active_link_pair();
    let link_id = sender.link_id;
    let local_identity = Identity::new();
    let (transport_tx, mut transport_rx) = mpsc::channel(8);
    let mut endpoint = TelephonyRnsEndpoint::register(transport_tx, &local_identity).unwrap();
    let _registration = transport_rx.try_recv().unwrap();
    let (_event_tx, event_rx) = mpsc::channel(1);
    let (bind_result_tx, bind_result_rx) = oneshot::channel();
    bind_result_tx.send(LinkEndpointBindResult::Bound).unwrap();
    let (lifecycle_tx, lifecycle_rx) = mpsc::unbounded_channel();
    endpoint.outgoing_links.insert(
        link_id,
        OutgoingLinkState {
            link: sender,
            event_rx,
            endpoint: Some(OutgoingEndpointState {
                interface_owner: None,
                attached_interface: 7,
                bind_result_rx: Some(bind_result_rx),
                lifecycle_rx,
            }),
        },
    );
    lifecycle_tx
        .send(LinkEndpointLifecycleEvent {
            binding: LinkEndpointBinding {
                interface_owner: None,
                link_id,
                interface_id: 7,
                role: LinkEndpointRole::Initiator,
            },
            reason: rns_transport::messages::LinkEndpointTerminalReason::InterfaceRemoved,
            dropped_packets: 0,
        })
        .unwrap();

    assert_eq!(
        endpoint.try_recv_link_event().unwrap(),
        Some(TelephonyLinkEvent::LinkClosed { link_id })
    );
    assert!(!endpoint.outgoing_links.contains_key(&link_id));
    assert_eq!(endpoint.try_recv_link_event().unwrap(), None);
}

#[test]
fn outgoing_link_attempt_timeout_is_driven_by_endpoint_tick() {
    let local_identity = Identity::new();
    let remote_identity = Identity::new();
    let (transport_tx, mut transport_rx) = mpsc::channel(8);
    let mut endpoint = TelephonyRnsEndpoint::register(transport_tx, &local_identity).unwrap();
    let _registration = transport_rx.try_recv().unwrap();
    let (event_tx, event_rx) = mpsc::channel(1);
    let (mut link, _request) = Link::new_initiator(link(0xA9), 1);
    link.establishment_timeout = Duration::ZERO;
    let link_id = link.link_id;
    endpoint.outgoing_attempts.insert(
        link_id,
        OutgoingLinkAttempt {
            dispatch_result: None,
            link,
            remote_public_key: remote_identity.get_public_key(),
            event_rx,
        },
    );

    event_tx
        .try_send(DestinationEvent::InboundPacket {
            interface_owner: None,
            raw: Bytes::from(link_proof_packet(link_id, &[0xA5; 96])),
            interface_id: 44,
            metrics: PacketMetrics {
                rssi: Some(-1.0),
                snr: Some(60.0),
                q: Some(100.0),
            },
        })
        .unwrap();
    assert_eq!(endpoint.try_recv_link_event().unwrap(), None);
    let pending = &endpoint.outgoing_attempts[&link_id].link;
    assert_eq!(pending.state, rns_link::link::LinkState::Pending);
    assert_eq!(pending.get_rssi(), None);
    assert!(matches!(
        transport_rx.try_recv(),
        Err(mpsc::error::TryRecvError::Empty)
    ));

    endpoint.tick_reticulum();
    assert_eq!(
        endpoint.try_recv_link_event().unwrap(),
        Some(TelephonyLinkEvent::LinkClosed { link_id })
    );
    assert!(!endpoint.outgoing_attempts.contains_key(&link_id));
}

#[test]
fn outgoing_keepalive_tick_uses_reliable_initiator_endpoint() {
    let (mut sender, _receiver) = active_link_pair();
    let link_id = sender.link_id;
    sender.keepalive.last_inbound = std::time::Instant::now() - Duration::from_secs(10);
    sender.keepalive.last_outbound = Some(std::time::Instant::now() - Duration::from_secs(10));
    sender.keepalive.keepalive_interval = Duration::from_secs(5);
    sender.keepalive.stale_time = Duration::from_secs(60);
    let local_identity = Identity::new();
    let (transport_tx, mut transport_rx) = mpsc::channel(8);
    let mut endpoint = TelephonyRnsEndpoint::register(transport_tx, &local_identity).unwrap();
    let _registration = transport_rx.try_recv().unwrap();
    let (_event_tx, event_rx) = mpsc::channel(1);
    endpoint.outgoing_links.insert(
        link_id,
        OutgoingLinkState {
            link: sender,
            event_rx,
            endpoint: None,
        },
    );

    endpoint.tick_reticulum();
    let keepalive = transport_rx.try_recv().unwrap();
    let TransportMessage::SendLinkEndpoint {
        link_id: sent_link_id,
        role,
        request,
        ..
    } = keepalive
    else {
        panic!("keepalive must use reliable exact-interface egress, got {keepalive:?}");
    };
    let (header, offset) = rns_wire::header::PacketHeader::unpack(&request.raw).unwrap();
    assert_eq!(sent_link_id, link_id);
    assert_eq!(role, LinkEndpointRole::Initiator);
    assert_eq!(header.context, rns_wire::context::PacketContext::Keepalive);
    assert_eq!(
        &request.raw[offset..],
        &[rns_link::constants::KEEPALIVE_REQUEST]
    );
}

/// Only a keepalive response is evidence of the callee (Link.py's initiator
/// drops a request unseen).
#[test]
fn outgoing_link_counts_keepalive_responses_not_requests() {
    let (mut sender, _receiver) = active_link_pair();
    let link_id = sender.link_id;
    let silent = Duration::from_secs(30);
    sender.keepalive.last_inbound = std::time::Instant::now() - silent;
    let local_identity = Identity::new();
    let (transport_tx, mut transport_rx) = mpsc::channel(8);
    let mut endpoint = TelephonyRnsEndpoint::register(transport_tx, &local_identity).unwrap();
    let _registration = transport_rx.try_recv().unwrap();
    let (event_tx, event_rx) = mpsc::channel(4);
    endpoint.outgoing_links.insert(
        link_id,
        OutgoingLinkState {
            link: sender,
            event_rx,
            endpoint: None,
        },
    );
    let keepalive = |body: u8| DestinationEvent::InboundPacket {
        interface_owner: None,
        raw: Bytes::from(link_data_packet(
            link_id,
            rns_wire::context::PacketContext::Keepalive,
            &[body],
        )),
        interface_id: 1,
        metrics: PacketMetrics::default(),
    };

    event_tx
        .try_send(keepalive(rns_link::constants::KEEPALIVE_REQUEST))
        .unwrap();
    assert!(endpoint.try_recv_outgoing_event().unwrap().is_none());
    assert!(
        endpoint.outgoing_links[&link_id]
            .link
            .keepalive
            .since_inbound()
            >= silent
    );

    event_tx
        .try_send(keepalive(rns_link::constants::KEEPALIVE_RESPONSE))
        .unwrap();
    assert!(endpoint.try_recv_outgoing_event().unwrap().is_none());
    assert!(
        endpoint.outgoing_links[&link_id]
            .link
            .keepalive
            .since_inbound()
            < silent
    );
}

#[test]
fn media_backpressure_drops_while_control_uses_reliable_endpoint_fifo() {
    let (sender, _receiver) = active_link_pair();
    let link_id = sender.link_id;
    let local_identity = Identity::new();
    let (transport_tx, mut transport_rx) = mpsc::channel(8);
    let mut endpoint = TelephonyRnsEndpoint::register(transport_tx, &local_identity).unwrap();
    let _registration = transport_rx.try_recv().unwrap();
    let (_event_tx, event_rx) = mpsc::channel(1);
    endpoint.outgoing_links.insert(
        link_id,
        OutgoingLinkState {
            link: sender,
            event_rx,
            endpoint: None,
        },
    );

    assert_eq!(
        endpoint
            .queue_frames(link_id, [Frame::new(CodecKind::Raw, [0x00, 0x01])],)
            .unwrap(),
        1
    );
    let media = transport_rx.try_recv().unwrap();
    let TransportMessage::SendLinkEndpointBestEffort {
        role, result_tx, ..
    } = media
    else {
        panic!("media must use best-effort exact-interface egress, got {media:?}");
    };
    assert_eq!(role, LinkEndpointRole::Initiator);
    result_tx
        .send(LinkEndpointSendResult::DroppedBackpressure)
        .unwrap();
    assert_eq!(endpoint.try_recv_link_event().unwrap(), None);
    assert_eq!(endpoint.media_drop_count(link_id), 1);

    endpoint
        .execute_command(&TelephonyCommand::SendSignal {
            link_id,
            signal: Signal::from(SignallingStatus::Established),
        })
        .unwrap();
    let control = transport_rx.try_recv().unwrap();
    let TransportMessage::SendLinkEndpoint {
        role, result_tx, ..
    } = control
    else {
        panic!("signalling must use reliable exact-interface egress, got {control:?}");
    };
    assert_eq!(role, LinkEndpointRole::Initiator);
    result_tx
        .send(LinkEndpointSendResult::Queued { depth: 1 })
        .unwrap();
    assert_eq!(endpoint.try_recv_link_event().unwrap(), None);
    assert!(endpoint.outgoing_links.contains_key(&link_id));
}

#[test]
fn outgoing_teardown_is_atomic_final_endpoint_send() {
    let (sender, _receiver) = active_link_pair();
    let link_id = sender.link_id;
    let local_identity = Identity::new();
    let (transport_tx, mut transport_rx) = mpsc::channel(8);
    let mut endpoint = TelephonyRnsEndpoint::register(transport_tx, &local_identity).unwrap();
    let _registration = transport_rx.try_recv().unwrap();
    let (_event_tx, event_rx) = mpsc::channel(1);
    endpoint.outgoing_links.insert(
        link_id,
        OutgoingLinkState {
            link: sender,
            event_rx,
            endpoint: None,
        },
    );

    endpoint
        .execute_command(&TelephonyCommand::TeardownLink { link_id })
        .unwrap();
    let final_send = transport_rx.try_recv().unwrap();
    assert!(matches!(
        final_send,
        TransportMessage::SendLinkEndpointAndUnbind {
            link_id: id,
            role: LinkEndpointRole::Initiator,
            ..
        } if id == link_id
    ));
    assert!(transport_rx.try_recv().is_err());
}

#[tokio::test]
async fn native_codec2_duplex_and_input_lease_use_the_real_link() {
    use std::sync::Arc;
    for profile in [
        Profile::BandwidthUltraLow,
        Profile::BandwidthVeryLow,
        Profile::BandwidthLow,
    ] {
        let (mut service, remote, link_id, incoming, mut events, mut transport) =
            established_outgoing_service_with_transport(profile, 0x95, 32);
        let gate = Arc::new(AudioTransmitGate::new());
        let (source, frames) = mpsc::channel(3);
        assert!(
            service
                .handle_control(TelephonyControl::StartAudioStream {
                    link_id,
                    profile,
                    frames,
                    gate: Some(gate.clone())
                })
                .await
        );
        assert!(matches!(
            events.recv().await.unwrap(),
            TelephonyServiceEvent::AudioTransmitStreamStarted { .. }
        ));
        source
            .try_send(synthetic_frame_for_profile(profile))
            .unwrap();
        assert!(service.pump_opus_stream().await);
        assert!(transport.try_recv().is_err());
        assert!(gate.update(1, true));
        // Opening a new lease drops any samples queued before that edge.
        source
            .try_send(synthetic_frame_for_profile(profile))
            .unwrap();
        assert!(service.pump_opus_stream().await);
        assert!(transport.try_recv().is_err());
        source
            .try_send(synthetic_frame_for_profile(profile))
            .unwrap();
        assert!(service.pump_opus_stream().await);
        assert!(matches!(
            events.recv().await.unwrap(),
            TelephonyServiceEvent::MediaSent { .. }
        ));
        let (_, encrypted) = take_outbound(&mut transport);
        let packet = LxstPacket::decode(&remote.decrypt(&encrypted).unwrap()).unwrap();
        assert_eq!(packet.frames.len(), 1);
        assert_eq!(packet.frames[0].codec, CodecKind::Codec2);
        assert_eq!(
            packet.frames[0].payload.len(),
            if profile == Profile::BandwidthUltraLow {
                41
            } else if profile == Profile::BandwidthVeryLow {
                65
            } else {
                81
            }
        );
        let mut decoder = media::ReceiveDecoder::new(profile);
        assert_eq!(
            decoder
                .decode_frame(&packet.frames[0])
                .unwrap()
                .sample_frames(),
            profile.sample_frames_per_packet()
        );
        source
            .try_send(synthetic_frame_for_profile(profile))
            .unwrap();
        assert!(gate.update(2, false));
        assert!(!gate.update(1, true));
        assert!(service.pump_opus_stream().await);
        assert!(transport.try_recv().is_err());
        let (sink, mut output) = mpsc::channel(3);
        service.start_opus_receive_stream(sink).await.unwrap();
        assert!(matches!(
            events.recv().await.unwrap(),
            TelephonyServiceEvent::AudioReceiveStreamStarted { .. }
        ));
        let mut encoder = media::AudioEncoder::new(profile).unwrap();
        let frame = encoder
            .encode_frame(&synthetic_frame_for_profile(profile))
            .unwrap();
        let encrypted = remote
            .encrypt(&LxstPacket::frame(frame).encode().unwrap())
            .unwrap();
        incoming
            .try_send(DestinationEvent::InboundPacket {
                interface_owner: None,
                raw: Bytes::from(link_data_packet(
                    link_id,
                    rns_wire::context::PacketContext::None,
                    &encrypted,
                )),
                interface_id: 1,
                metrics: PacketMetrics::default(),
            })
            .unwrap();
        assert!(service.drive_ready().await);
        let decoded = output.try_recv().unwrap();
        assert_eq!(decoded.sample_frames(), profile.sample_frames_per_packet());
        assert!(
            decoded
                .samples
                .iter()
                .all(|v| v.is_finite() && (-1.0..=1.0).contains(v))
        );
        gate.close();
        assert!(!gate.update(3, true));
    }
}

#[test]
fn native_codec2_rejects_bad_shapes_and_mode_without_poisoning_valid_media() {
    for profile in [
        Profile::BandwidthUltraLow,
        Profile::BandwidthVeryLow,
        Profile::BandwidthLow,
    ] {
        let mut encoder = media::AudioEncoder::new(profile).unwrap();
        let mut invalid = synthetic_frame_for_profile(profile);
        invalid.samples[0] = f32::NAN;
        assert!(encoder.encode_frame(&invalid).is_err());
        let mut packet = encoder
            .encode_frame(&synthetic_frame_for_profile(profile))
            .unwrap();
        let mut decoder = media::ReceiveDecoder::new(profile);
        let mode = packet.payload[0];
        packet.payload[0] ^= 1;
        assert!(decoder.decode_frame(&packet).is_err());
        packet.payload[0] = mode;
        assert!(decoder.decode_frame(&packet).is_ok());
    }
}

#[test]
fn native_codec2_refuses_a_frame_longer_than_a_second() {
    let profile = Profile::BandwidthUltraLow;
    let mut encoder = media::AudioEncoder::new(profile).unwrap();
    let packet = encoder
        .encode_frame(&synthetic_frame_for_profile(profile))
        .unwrap();
    // 700C: four bytes per 40 ms native frame.
    let native = packet.payload[1..5].to_vec();
    let frame = |native_frames: usize| {
        let mut payload = vec![packet.payload[0]];
        for _ in 0..native_frames {
            payload.extend_from_slice(&native);
        }
        Frame::new(packet.codec, payload)
    };
    let mut decoder = media::ReceiveDecoder::new(profile);
    assert!(decoder.decode_frame(&frame(25)).is_ok());
    assert!(decoder.decode_frame(&frame(26)).is_err());
    assert!(decoder.decode_frame(&frame(65_536)).is_err());
}

fn upstream_media_vectors() -> serde_json::Value {
    let vectors: serde_json::Value =
        serde_json::from_str(include_str!("../tests/fixtures/media_vectors.json")).unwrap();
    assert_eq!(vectors["lxst_version"], "0.6.0");
    assert_eq!(vectors["rns_version"], "1.6.0");
    vectors
}

#[test]
fn receive_decoder_follows_codec_of_each_frame_in_an_upstream_batch() {
    let vectors = upstream_media_vectors();
    let profile = Profile::QualityMedium;
    let mut decoder = media::ReceiveDecoder::new(profile);
    for entry in vectors["mixed_batch"].as_array().unwrap() {
        let bytes = hex::decode(entry["wire_hex"].as_str().unwrap()).unwrap();
        let frame = Frame::from_wire_bytes(&bytes).unwrap();
        let decoded = decoder
            .decode_frame(&frame)
            .unwrap_or_else(|err| panic!("{}: {err}", entry["name"]));
        // Upstream decoded at 48 kHz; the local profile plays at its own rate.
        let upstream_ms = entry["decoded_sample_frames"].as_u64().unwrap() as f64 / 48.0;
        let local_ms =
            decoded.sample_frames() as f64 * 1000.0 / f64::from(profile.sample_rate_hz());
        assert!(
            (upstream_ms - local_ms).abs() < 1.0,
            "{}: upstream {upstream_ms} ms, Rust {local_ms} ms",
            entry["name"]
        );
        assert_eq!(decoded.channels, profile.channels());
    }
}

#[test]
fn receive_decoder_skips_only_a_corrupt_frame() {
    let vectors = upstream_media_vectors();
    let mut decoder = media::ReceiveDecoder::new(Profile::QualityMedium);
    let frames = vectors["mixed_batch"]
        .as_array()
        .unwrap()
        .iter()
        .map(|entry| {
            Frame::from_wire_bytes(&hex::decode(entry["wire_hex"].as_str().unwrap()).unwrap())
                .unwrap()
        })
        .collect::<Vec<_>>();
    let mut corrupt = frames[1].clone();
    corrupt.payload[0] = 0x7F;
    assert!(decoder.decode_frame(&frames[0]).is_ok());
    assert!(decoder.decode_frame(&corrupt).is_err());
    assert!(decoder.decode_frame(&frames[2]).is_ok());
}

#[test]
fn profile_buffer_frames_match_upstream_table() {
    let vectors = upstream_media_vectors();
    for (wire, frames) in vectors["buffer_frames"].as_object().unwrap() {
        let profile = Profile::from_wire(wire.parse().unwrap()).unwrap();
        assert_eq!(
            u64::from(profile.buffer_frames()),
            frames.as_u64().unwrap(),
            "{profile:?}"
        );
    }
}

#[test]
fn raw_float128_matches_upstream_binary128_bytes() {
    let vectors = upstream_media_vectors();
    let raw128 = &vectors["raw128"];
    if raw128["longdouble_bits"] != 128 || raw128["longdouble_nmant"] != 112 {
        // Vectors produced on a platform without IEEE binary128 long double.
        return;
    }
    let payload = hex::decode(raw128["payload_hex"].as_str().unwrap()).unwrap();
    let samples = raw128["samples"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v.as_f64().unwrap() as f32)
        .collect::<Vec<_>>();
    let frame = RawAudioFrame::new(1, samples.clone()).unwrap();
    assert_eq!(frame.to_payload(RawBitDepth::Float128).unwrap(), payload);
    assert_eq!(
        RawAudioFrame::from_payload(&payload).unwrap().samples,
        samples
    );
}

#[test]
fn preferred_mode_signals_use_python_wire_values() {
    assert_eq!(Signal::from_wire(0xF1), Signal::from(CallMode::FullDuplex));
    assert_eq!(Signal::from_wire(0xF2), Signal::from(CallMode::HalfDuplex));
    assert_eq!(Signal::from_wire(0xF0), Signal::PreferredMode(0));
    assert_eq!(Signal::from_wire(0xF3).wire_value(), 0xF3);
    assert_eq!(
        Signal::from_wire(0xFF + 0x40),
        Signal::from(Profile::QualityMedium)
    );
}

fn outgoing_service_at_status(
    status: Option<SignallingStatus>,
    profile: Profile,
    config: TelephonyServiceConfig,
) -> (
    TelephonyService,
    Link,
    LinkId,
    mpsc::Receiver<TransportMessage>,
    mpsc::Receiver<TelephonyServiceEvent>,
) {
    let (sender, receiver) = active_link_pair();
    let link_id = sender.link_id;
    let (transport_tx, mut transport_rx) = mpsc::channel(32);
    let mut endpoint = TelephonyRnsEndpoint::register(transport_tx, &Identity::new()).unwrap();
    let _listener_registration = transport_rx.try_recv().unwrap();
    let (_link_event_tx, event_rx) = mpsc::channel(4);
    endpoint.outgoing_links.insert(
        link_id,
        OutgoingLinkState {
            link: sender,
            event_rx,
            endpoint: None,
        },
    );
    let mut core = TelephonyRuntimeCore::new();
    core.start_outgoing_call(link_id, identity(0xC1), Some(profile))
        .unwrap();
    let order = [
        SignallingStatus::Available,
        SignallingStatus::Ringing,
        SignallingStatus::Connecting,
        SignallingStatus::Established,
    ];
    if let Some(target) = status {
        for step in order {
            core.accept_lxst_plaintext(link_id, &packet([Signal::from(step)]))
                .unwrap();
            if step == target {
                break;
            }
        }
    }
    let (_control_tx, control_rx) = mpsc::channel(4);
    let (event_tx, event_rx) = mpsc::channel(64);
    (
        TelephonyService::with_config(endpoint, core, control_rx, event_tx, config),
        receiver,
        link_id,
        transport_rx,
        event_rx,
    )
}

fn quiet_config() -> TelephonyServiceConfig {
    TelephonyServiceConfig {
        announce_on_start: false,
        announce_interval: None,
        ..TelephonyServiceConfig::default()
    }
}

#[test]
fn caller_sends_profile_and_mode_in_one_packet_on_ringing() {
    let (mut service, receiver, link_id, mut transport_rx, _events) = outgoing_service_at_status(
        Some(SignallingStatus::Available),
        Profile::QualityMedium,
        quiet_config(),
    );
    let step = service
        .core
        .accept_lxst_plaintext(link_id, &packet([Signal::from(SignallingStatus::Ringing)]))
        .unwrap();
    service.endpoint.execute_commands(&step.commands).unwrap();
    let (_header, encrypted) = take_outbound(&mut transport_rx);
    let plaintext = receiver.decrypt(&encrypted).unwrap();
    // Bytes produced by upstream LXST 0.6.0 for QUALITY_MEDIUM / MODE_FULL_DUPLEX.
    assert_eq!(hex::encode(&plaintext), "810092cd013fccf1");
    assert!(transport_rx.try_recv().is_err());
}

#[tokio::test(start_paused = true)]
async fn outgoing_call_ends_when_callee_does_not_ring_within_connect_time() {
    let (mut service, _receiver, _link_id, _transport_rx, mut events) = outgoing_service_at_status(
        Some(SignallingStatus::Available),
        Profile::QualityMedium,
        quiet_config(),
    );
    let _ = service.refresh_active_timeout();
    tokio::time::advance(Duration::from_millis(4_900)).await;
    assert!(service.handle_due_timeout().await);
    assert!(service.core.active_call().is_some());
    tokio::time::advance(Duration::from_millis(100)).await;
    assert!(service.handle_due_timeout().await);
    assert!(service.core.active_call().is_none());
    assert!(
        collect_ready_service_events(&mut events)
            .iter()
            .any(|event| matches!(event, TelephonyServiceEvent::CallTerminated { .. }))
    );
}

#[tokio::test(start_paused = true)]
async fn ringing_outgoing_call_ends_at_wait_time_from_call_start() {
    let (mut service, _receiver, link_id, _transport_rx, _events) =
        outgoing_service_at_status(None, Profile::QualityMedium, quiet_config());
    let _ = service.refresh_active_timeout();
    tokio::time::advance(Duration::from_secs(4)).await;
    for status in [SignallingStatus::Available, SignallingStatus::Ringing] {
        service
            .core
            .accept_lxst_plaintext(link_id, &packet([Signal::from(status)]))
            .unwrap();
    }
    let _ = service.refresh_active_timeout();
    tokio::time::advance(Duration::from_millis(65_900)).await;
    assert!(service.handle_due_timeout().await);
    assert!(service.core.active_call().is_some());
    tokio::time::advance(Duration::from_millis(100)).await;
    assert!(service.handle_due_timeout().await);
    assert!(service.core.active_call().is_none());
}

#[tokio::test]
async fn squelched_call_sends_no_media() {
    let profile = Profile::QualityMedium;
    let (mut service, _receiver, _link_id, mut transport_rx, _events) =
        outgoing_service_at_status(Some(SignallingStatus::Established), profile, quiet_config());
    assert!(
        service
            .handle_control(TelephonyControl::SquelchTransmit(true))
            .await
    );
    service
        .send_opus_frames(profile, vec![synthetic_frame_for_profile(profile)])
        .await
        .unwrap();
    assert!(transport_rx.try_recv().is_err());
    assert!(
        service
            .handle_control(TelephonyControl::SquelchTransmit(false))
            .await
    );
    service
        .send_opus_frames(profile, vec![synthetic_frame_for_profile(profile)])
        .await
        .unwrap();
    let _ = take_outbound(&mut transport_rx);
}

#[test]
fn unanswered_incoming_call_drops_a_packet_from_its_first_signal_below_mode() {
    for stop in [
        Signal::from(SignallingStatus::Connecting),
        Signal::Raw(0x50),
    ] {
        let link_id = link(0x61);
        let mut core = TelephonyRuntimeCore::new();
        core.incoming_link_established(link_id);
        core.caller_identified(link_id, identity(0x5A)).unwrap();
        let step = core
            .accept_lxst_plaintext(
                link_id,
                &packet([
                    Signal::from(Profile::BandwidthLow),
                    stop,
                    Signal::from(CallMode::HalfDuplex),
                ]),
            )
            .unwrap();
        assert_eq!(
            step.commands,
            vec![
                TelephonyCommand::SelectProfile {
                    link_id,
                    profile: Profile::BandwidthLow,
                },
                TelephonyCommand::IgnoredSignal {
                    link_id,
                    signal: stop,
                },
            ]
        );
        assert_eq!(core.snapshot().active_call.unwrap().mode, None);
    }
}

#[tokio::test]
async fn remote_half_duplex_switch_squelches_and_local_switch_signals() {
    let profile = Profile::QualityMedium;
    let (mut service, receiver, link_id, mut transport_rx, _events) =
        outgoing_service_at_status(Some(SignallingStatus::Established), profile, quiet_config());
    let step = service
        .core
        .accept_lxst_plaintext(link_id, &packet([Signal::from(CallMode::HalfDuplex)]))
        .unwrap();
    assert_eq!(
        step.commands,
        vec![TelephonyCommand::SwitchMode {
            link_id,
            mode: CallMode::HalfDuplex,
        }]
    );
    service
        .send_opus_frames(profile, vec![synthetic_frame_for_profile(profile)])
        .await
        .unwrap();
    assert!(transport_rx.try_recv().is_err());

    assert!(
        service
            .handle_control(TelephonyControl::SwitchMode {
                mode: CallMode::FullDuplex,
            })
            .await
    );
    let (_header, encrypted) = take_outbound(&mut transport_rx);
    let sent = LxstPacket::decode(&receiver.decrypt(&encrypted).unwrap()).unwrap();
    assert_eq!(sent.signals, vec![Signal::from(CallMode::FullDuplex)]);
    assert!(
        !service
            .core
            .snapshot()
            .active_call
            .unwrap()
            .transmit_squelched
    );
}

#[tokio::test(start_paused = true)]
async fn line_is_busy_while_outgoing_call_discovers_path() {
    let (transport_tx, mut transport_rx) = mpsc::channel(32);
    let endpoint = TelephonyRnsEndpoint::register(transport_tx, &Identity::new()).unwrap();
    let _listener_registration = transport_rx.try_recv().unwrap();
    let (_control_tx, control_rx) = mpsc::channel(4);
    let (event_tx, mut events) = mpsc::channel(64);
    let mut service = TelephonyService::with_config(
        endpoint,
        TelephonyRuntimeCore::new(),
        control_rx,
        event_tx,
        quiet_config(),
    );
    assert!(
        service
            .handle_control(TelephonyControl::Call {
                remote_identity: identity(0xD1),
                profile: None,
                mode: None,
                discovery_timeout: Duration::from_secs(30),
            })
            .await
    );
    assert!(service.core.line_busy());
    let incoming = link(0xD2);
    assert_eq!(
        service.core.incoming_link_established(incoming),
        vec![
            TelephonyCommand::SendSignal {
                link_id: incoming,
                signal: Signal::from(SignallingStatus::Busy),
            },
            TelephonyCommand::TeardownLink { link_id: incoming },
        ]
    );

    assert!(
        service
            .handle_control(TelephonyControl::Hangup {
                ring_timeout: false
            })
            .await
    );
    assert!(!service.core.line_busy());
    assert!(
        collect_ready_service_events(&mut events)
            .iter()
            .any(|event| matches!(
                event,
                TelephonyServiceEvent::OutgoingCallFailed { message, .. } if message == "cancelled"
            ))
    );
    assert_eq!(
        service.core.incoming_link_established(link(0xD3)),
        vec![TelephonyCommand::SendSignal {
            link_id: link(0xD3),
            signal: Signal::from(SignallingStatus::Available),
        }]
    );
}

#[tokio::test]
async fn hangup_during_discovery_also_ends_the_active_call() {
    let (mut service, receiver, link_id, mut transport_rx, mut events) =
        ringing_incoming_service(16, 32, quiet_config());
    let _destination_registration = transport_rx.try_recv().unwrap();
    service.outgoing_discovery = Some(OutgoingDiscoveryState {
        remote_identity: identity(0xD4),
        profile: None,
        mode: None,
    });
    assert!(
        service
            .handle_control(TelephonyControl::Hangup {
                ring_timeout: false
            })
            .await
    );
    assert!(service.outgoing_discovery.is_none());
    assert!(service.core.active_call().is_none());
    let (_header, encrypted) = take_outbound(&mut transport_rx);
    let sent = LxstPacket::decode(&receiver.decrypt(&encrypted).unwrap()).unwrap();
    assert_eq!(sent.signals, vec![Signal::from(SignallingStatus::Rejected)]);
    assert!(
        collect_ready_service_events(&mut events)
            .iter()
            .any(|event| matches!(
                event,
                TelephonyServiceEvent::CallTerminated { link_id: ended, .. } if *ended == link_id
            ))
    );
}

#[tokio::test]
async fn an_exact_hangup_for_an_earlier_call_leaves_the_ringing_one() {
    let (mut service, receiver, link_id, mut transport_rx, mut events) =
        ringing_incoming_service(16, 32, quiet_config());
    let _destination_registration = transport_rx.try_recv().unwrap();
    service.outgoing_discovery = Some(OutgoingDiscoveryState {
        remote_identity: identity(0xD5),
        profile: None,
        mode: None,
    });
    let _ = collect_ready_service_events(&mut events);

    assert!(
        service
            .handle_control(TelephonyControl::HangupExact {
                expected_link_id: link(0xEE),
                ring_timeout: false,
            })
            .await
    );
    assert_eq!(
        service.core.active_call().unwrap().call.status(),
        SignallingStatus::Ringing
    );
    assert!(service.outgoing_discovery.is_some());
    assert!(transport_rx.try_recv().is_err());
    assert!(
        collect_ready_service_events(&mut events)
            .iter()
            .all(|event| !matches!(event, TelephonyServiceEvent::CallTerminated { .. }))
    );

    assert!(
        service
            .handle_control(TelephonyControl::HangupExact {
                expected_link_id: link_id,
                ring_timeout: false,
            })
            .await
    );
    assert!(service.core.active_call().is_none());
    assert!(service.outgoing_discovery.is_some());
    let (_header, encrypted) = take_outbound(&mut transport_rx);
    let sent = LxstPacket::decode(&receiver.decrypt(&encrypted).unwrap()).unwrap();
    assert_eq!(sent.signals, vec![Signal::from(SignallingStatus::Rejected)]);
    assert!(
        collect_ready_service_events(&mut events)
            .iter()
            .any(|event| matches!(
                event,
                TelephonyServiceEvent::CallTerminated { link_id: ended, .. } if *ended == link_id
            ))
    );
}

#[tokio::test(start_paused = true)]
async fn path_discovery_is_bounded_by_wait_time_from_call_start() {
    let (transport_tx, mut transport_rx) = mpsc::channel(32);
    let endpoint = TelephonyRnsEndpoint::register(transport_tx, &Identity::new()).unwrap();
    let _listener_registration = transport_rx.try_recv().unwrap();
    let (control_tx, control_rx) = mpsc::channel(4);
    let (event_tx, mut events) = mpsc::channel(64);
    let service = TelephonyService::with_config(
        endpoint,
        TelephonyRuntimeCore::new(),
        control_rx,
        event_tx,
        TelephonyServiceConfig {
            outgoing_call_timeout: Some(Duration::from_secs(3)),
            ..quiet_config()
        },
    );
    let task = tokio::spawn(service.run());
    let started = Instant::now();
    control_tx
        .send(TelephonyControl::Call {
            remote_identity: identity(0xD5),
            profile: None,
            mode: None,
            discovery_timeout: Duration::from_secs(10),
        })
        .await
        .unwrap();
    let responder = tokio::spawn(async move {
        while let Some(message) = transport_rx.recv().await {
            if let TransportMessage::Rpc { query, response_tx } = message {
                let response = match query {
                    TransportQuery::DropPath { .. } => TransportQueryResponse::BoolResult(true),
                    _ => TransportQueryResponse::RecalledDestination(None),
                };
                let _ = response_tx.send(response);
            }
        }
    });
    loop {
        let event = timeout(Duration::from_secs(20), events.recv())
            .await
            .unwrap()
            .unwrap();
        if matches!(event, TelephonyServiceEvent::OutgoingCallFailed { .. }) {
            break;
        }
    }
    let elapsed = started.elapsed();
    assert!(elapsed <= Duration::from_millis(3_200), "{elapsed:?}");
    control_tx.send(TelephonyControl::Shutdown).await.unwrap();
    task.await.unwrap();
    responder.abort();
}

#[tokio::test]
async fn known_peer_call_sends_no_path_request_or_drop() {
    let remote = Identity::new();
    let remote_destination = telephony_destination_hash(&remote.hash);
    let (transport_tx, mut transport_rx) = mpsc::channel(64);
    let endpoint = TelephonyRnsEndpoint::register(transport_tx, &Identity::new()).unwrap();
    let _listener_registration = transport_rx.try_recv().unwrap();
    let (control_tx, control_rx) = mpsc::channel(4);
    let (event_tx, mut events) = mpsc::channel(64);
    let task = tokio::spawn(
        TelephonyService::with_config(
            endpoint,
            TelephonyRuntimeCore::new(),
            control_rx,
            event_tx,
            quiet_config(),
        )
        .run(),
    );
    control_tx
        .send(TelephonyControl::Call {
            remote_identity: remote.hash,
            profile: None,
            mode: None,
            discovery_timeout: Duration::from_secs(5),
        })
        .await
        .unwrap();
    let (mut path_requests, mut drops, mut link_requests) = (0, 0, 0);
    while link_requests == 0 {
        let message = timeout(Duration::from_secs(5), transport_rx.recv())
            .await
            .unwrap()
            .unwrap();
        match message {
            TransportMessage::RequestPath { destination_hash }
            | TransportMessage::RequestPathWithOptions {
                destination_hash, ..
            } if destination_hash == remote_destination => path_requests += 1,
            TransportMessage::AwaitPath { reply, .. } => {
                let _ = reply.send(true);
            }
            TransportMessage::SendLinkRequest { result_tx, .. } => {
                link_requests += 1;
                let _ = result_tx.send(Ok(()));
            }
            TransportMessage::Rpc { query, response_tx } => {
                let response = match query {
                    TransportQuery::RecallDestination { dest } => {
                        TransportQueryResponse::RecalledDestination(Some(recalled_destination(
                            dest,
                            1,
                            remote.get_public_key(),
                        )))
                    }
                    TransportQuery::DropPath { .. } => {
                        drops += 1;
                        TransportQueryResponse::BoolResult(true)
                    }
                    TransportQuery::GetPathTable => {
                        TransportQueryResponse::PathTable(vec![path_entry(remote_destination, 1)])
                    }
                    _ => TransportQueryResponse::Ok,
                };
                let _ = response_tx.send(response);
            }
            _ => {}
        }
        while events.try_recv().is_ok() {}
    }
    assert_eq!((path_requests, drops), (0, 0));
    control_tx.send(TelephonyControl::Shutdown).await.unwrap();
    task.abort();
}

async fn answer_no_link_cost(
    transport_rx: &mut mpsc::Receiver<TransportMessage>,
    destination_hash: [u8; 16],
) {
    let rpc = transport_rx.recv().await.unwrap();
    let TransportMessage::Rpc { query, response_tx } = rpc else {
        panic!("expected link cost recall, got {rpc:?}");
    };
    assert!(matches!(query, TransportQuery::RecallLinkCost { dest } if dest == destination_hash));
    response_tx
        .send(TransportQueryResponse::FloatResult(None))
        .unwrap();
    // The link request then asks which MTU to signal; none is known here.
    let rpc = transport_rx.recv().await.unwrap();
    let TransportMessage::Rpc { query, response_tx } = rpc else {
        panic!("expected next-hop MTU query, got {rpc:?}");
    };
    assert!(
        matches!(query, TransportQuery::GetNextHopHardwareMtu { dest } if dest == destination_hash)
    );
    response_tx
        .send(TransportQueryResponse::IntResult(-1))
        .unwrap();
}
