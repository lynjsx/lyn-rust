//! BayaniCoop's data: members, savings, loans, the store, raffles, petty cash and the board, as one JSON document that is kept
//! in SQLite and changed under a lock. `ui/actions/coop.lynrs` gives what it returns the types the pages work with.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use lyn::crypto::{hash_password, random_bytes, verify_password};
use lyn::dates::{format_ts_iso, now_ts, today_ymd};
use lyn::db::{Connection, SqlValue};
use lyn::http::{Request, Response, RpcError};
use lyn::json::Json;
use lyn::live::LiveHub;

use super::session::Session;

#[derive(Clone)]
pub struct Store {
    state: Arc<Mutex<Coop>>,
    db: Connection,
    live: LiveHub,
    pub session: Session,
    /// Whether visitors may use the members that the demo starts with.
    pub samples: bool,
}

/// The password of the members that the demo starts with.
pub const SAMPLE_PASSWORD: &str = "coop1234";

pub struct Coop {
    next_ids: BTreeMap<String, i64>,
    treasury: Treasury,
    members: Vec<Json>,
    loan_configs: Vec<Json>,
    loans: Vec<Json>,
    co_maker_requests: Vec<Json>,
    store_products: Vec<Json>,
    store_orders: Vec<Json>,
    petty_cash: Json,
    board_resolutions: Vec<Json>,
    raffles: Vec<Json>,
    savings_txns: Vec<Json>,
    audit_logs: Vec<Json>,
}

struct Treasury {
    cash_on_hand: f64,
    interest_earned: f64,
    fees_earned: f64,
    store_revenue: f64,
    dividends_paid: f64,
}

impl Coop {
    fn next_id(&mut self, key: &str) -> i64 {
        let e = self.next_ids.entry(key.to_string()).or_insert(1);
        let id = *e;
        *e += 1;
        id
    }

    fn to_json(&self) -> Json {
        let mut nids = Json::object();
        for (k, v) in &self.next_ids {
            nids.insert(k.clone(), Json::Int(*v));
        }
        Json::from_pairs([
            ("next_ids", nids),
            (
                "treasury",
                Json::from_pairs([
                    ("cash_on_hand", Json::Float(self.treasury.cash_on_hand)),
                    ("interest_earned", Json::Float(self.treasury.interest_earned)),
                    ("fees_earned", Json::Float(self.treasury.fees_earned)),
                    ("store_revenue", Json::Float(self.treasury.store_revenue)),
                    ("dividends_paid", Json::Float(self.treasury.dividends_paid)),
                ]),
            ),
            ("members", Json::Array(self.members.clone())),
            ("loan_configs", Json::Array(self.loan_configs.clone())),
            ("loans", Json::Array(self.loans.clone())),
            ("co_maker_requests", Json::Array(self.co_maker_requests.clone())),
            ("store_products", Json::Array(self.store_products.clone())),
            ("store_orders", Json::Array(self.store_orders.clone())),
            ("petty_cash", self.petty_cash.clone()),
            ("board_resolutions", Json::Array(self.board_resolutions.clone())),
            ("raffles", Json::Array(self.raffles.clone())),
            ("savings_txns", Json::Array(self.savings_txns.clone())),
            ("audit_logs", Json::Array(self.audit_logs.clone())),
        ])
    }

    fn from_json(root: &Json) -> Option<Self> {
        let mut next_ids = BTreeMap::new();
        if let Some(Json::Object(pairs)) = root.get("next_ids") {
            for (k, v) in pairs {
                next_ids.insert(k.clone(), v.as_i64().unwrap_or(1));
            }
        }
        let tr = root.get("treasury")?;
        let treasury = Treasury {
            cash_on_hand: j_f64(tr, "cash_on_hand"),
            interest_earned: j_f64(tr, "interest_earned"),
            fees_earned: j_f64(tr, "fees_earned"),
            store_revenue: j_f64(tr, "store_revenue"),
            dividends_paid: j_f64(tr, "dividends_paid"),
        };
        Some(Self {
            next_ids,
            treasury,
            members: j_arr(root, "members"),
            loan_configs: j_arr(root, "loan_configs"),
            loans: j_arr(root, "loans"),
            co_maker_requests: j_arr(root, "co_maker_requests"),
            store_products: j_arr(root, "store_products"),
            store_orders: j_arr(root, "store_orders"),
            petty_cash: root.get("petty_cash")?.clone(),
            board_resolutions: j_arr(root, "board_resolutions"),
            raffles: j_arr(root, "raffles"),
            savings_txns: j_arr(root, "savings_txns"),
            audit_logs: j_arr(root, "audit_logs"),
        })
    }

    fn seed() -> Self {
        let members = vec![
            member_json(
                1,
                "COOP-2026-001",
                "Elena Santos",
                "elena@coop.local",
                "0917-555-0101",
                "Executive Governance",
                "14 Mabini St, Quezon City",
                "active",
                false,
                "none",
                0.0,
                true,
                "chair",
                85000.0,
                42000.0,
                50000.0,
                420,
                0.0,
                "2025-01-10T09:00:00.000Z",
            ),
            member_json(
                2,
                "COOP-2026-002",
                "Marco Reyes",
                "marco@coop.local",
                "0917-555-0102",
                "Credit & Loans Desk",
                "88 Rizal Ave, Pasig City",
                "active",
                true,
                "loan_officer",
                38000.0,
                false,
                "none",
                45000.0,
                26500.0,
                15000.0,
                210,
                0.0,
                "2025-02-01T09:00:00.000Z",
            ),
            member_json(
                3,
                "COOP-2026-003",
                "Carla Mendoza",
                "carla@coop.local",
                "0917-555-0103",
                "Operations",
                "22 Katipunan Rd, Quezon City",
                "active",
                false,
                "none",
                0.0,
                false,
                "none",
                32000.0,
                19800.0,
                10000.0,
                185,
                0.0,
                "2025-03-14T09:00:00.000Z",
            ),
            member_json(
                4,
                "COOP-2026-004",
                "David Lim",
                "david@coop.local",
                "0917-555-0104",
                "Treasury & Audit",
                "5 Ayala Ext, Makati City",
                "active",
                true,
                "accountant",
                44000.0,
                true,
                "treasurer",
                72000.0,
                54000.0,
                40000.0,
                340,
                0.0,
                "2025-01-15T09:00:00.000Z",
            ),
            member_json(
                5,
                "COOP-2026-005",
                "Sofia Cruz",
                "sofia@coop.local",
                "0917-555-0105",
                "Coop Mart & Petty Cash",
                "41 Shaw Blvd, Mandaluyong",
                "active",
                true,
                "store_clerk",
                29500.0,
                false,
                "none",
                28000.0,
                14200.0,
                0.0,
                160,
                0.0,
                "2025-04-02T09:00:00.000Z",
            ),
            member_json(
                6,
                "COOP-2026-006",
                "Ramon Torres",
                "ramon@coop.local",
                "0917-555-0106",
                "Engineering",
                "9 Ortigas Ave, San Juan",
                "active",
                false,
                "none",
                0.0,
                true,
                "director",
                60000.0,
                31000.0,
                25000.0,
                260,
                0.0,
                "2025-02-20T09:00:00.000Z",
            ),
            member_json(
                7,
                "COOP-2026-007",
                "Lia Navarro",
                "lia@coop.local",
                "0917-555-0107",
                "Customer Care",
                "77 Taft Ave, Manila",
                "pending",
                false,
                "none",
                0.0,
                false,
                "none",
                0.0,
                0.0,
                0.0,
                0,
                5000.0,
                "2026-11-29T14:20:00.000Z",
            ),
        ];

        let loan_configs = vec![
            loan_cfg_json(
                1,
                "REG",
                "Regular Multi-Purpose Loan",
                "Flexible member loan for education, home repair, or personal needs.",
                12.0,
                "diminishing",
                5000.0,
                150000.0,
                3,
                24,
                2.0,
                2,
                0.25,
                50000.0,
                false,
                true,
            ),
            loan_cfg_json(
                2,
                "EMG",
                "Emergency Assistance Loan",
                "Fast-track assistance for medical or urgent family needs.",
                6.0,
                "flat",
                2000.0,
                30000.0,
                3,
                12,
                1.0,
                1,
                0.1,
                25000.0,
                false,
                true,
            ),
            loan_cfg_json(
                3,
                "APP",
                "Appliance & Gadget Loan",
                "Zero-hassle financing for Coop Mart appliances and laptops.",
                10.0,
                "flat",
                5000.0,
                100000.0,
                6,
                24,
                1.5,
                1,
                0.15,
                40000.0,
                true,
                true,
            ),
            loan_cfg_json(
                4,
                "CAL",
                "Calamity & Livelihood Loan",
                "Low-rate recovery and small-enterprise support for active members.",
                4.0,
                "diminishing",
                5000.0,
                80000.0,
                6,
                36,
                0.5,
                1,
                0.1,
                50000.0,
                false,
                true,
            ),
        ];

        let store_products = vec![
            product_json(
                1,
                "APP-REF-230",
                "FrostFree Inverter Refrigerator 8.2 cu.ft",
                "Appliances",
                24990.0,
                22490.0,
                8,
                true,
                24,
                "Energy-saving dual-cooling inverter refrigerator with tempered glass shelves.",
            ),
            product_json(
                2,
                "APP-AC-150",
                "EcoCool Split-Type Inverter Aircon 1.5HP",
                "Appliances",
                32500.0,
                29500.0,
                6,
                true,
                36,
                "Whisper-quiet 1.5HP inverter air conditioner with fast cool mode.",
            ),
            product_json(
                3,
                "APP-WM-080",
                "TurboWash Automatic Washing Machine 8.5kg",
                "Appliances",
                18500.0,
                16800.0,
                10,
                true,
                24,
                "Top-load fully automatic washer with tub clean and air-dry spin.",
            ),
            product_json(
                4,
                "APP-TV-055",
                "VisionPlus 55\" 4K UHD Google Smart TV",
                "Appliances",
                27900.0,
                24900.0,
                5,
                true,
                24,
                "4K HDR display with Dolby Audio and built-in streaming apps.",
            ),
            product_json(
                5,
                "TECH-LT-014",
                "WorkPro 14\" Ryzen 5 Laptop (16GB / 512GB)",
                "Tech & Work",
                36900.0,
                33500.0,
                7,
                true,
                12,
                "Lightweight productivity laptop suitable for work-from-home & students.",
            ),
            product_json(
                6,
                "GRO-RICE-25",
                "Dinorado Premium Rice (25kg Sack)",
                "Groceries",
                1650.0,
                1480.0,
                65,
                false,
                0,
                "Fresh harvest aromatic white rice sourced directly from partner farmers.",
            ),
            product_json(
                7,
                "GRO-OIL-05",
                "Coop Harvest Cooking Oil (5L)",
                "Groceries",
                540.0,
                485.0,
                42,
                false,
                0,
                "Pure fortified vegetable cooking oil for household kitchens.",
            ),
            product_json(
                8,
                "HOM-FAN-016",
                "BreezeMax DC Inverter Stand Fan 16\"",
                "Home & Living",
                2890.0,
                2490.0,
                18,
                false,
                12,
                "12-speed brushless DC stand fan with remote control and timer.",
            ),
        ];

        let q1 = compute_quote(&loan_configs[0], 30000.0, 6, 0.0);
        let mut sch1 = build_schedule(&q1, "2026-09-01");
        let paid1 = j_f64(&sch1[0], "total");
        let paid2 = j_f64(&sch1[1], "total");
        sch1[0].insert("paid", Json::Bool(true));
        sch1[0].insert("paid_at", Json::from("2026-10-01T10:15:00.000Z"));
        sch1[1].insert("paid", Json::Bool(true));
        sch1[1].insert("paid_at", Json::from("2026-11-01T10:15:00.000Z"));
        let rem1 = round2(j_f64(&q1, "total_payable") - paid1 - paid2);

        let loans = vec![
            Json::from_pairs([
                ("id", Json::Int(1)),
                ("loan_number", Json::from("LN-2026-0001")),
                ("member_id", Json::Int(3)),
                ("member_name", Json::from("Carla Mendoza")),
                ("config_id", Json::Int(1)),
                ("config_code", Json::from("REG")),
                ("config_name", Json::from("Regular Multi-Purpose Loan")),
                ("is_appliance", Json::Bool(false)),
                ("appliance_product_id", Json::Null),
                ("appliance_name", Json::Null),
                ("order_id", Json::Null),
                ("cash_price", Json::Float(0.0)),
                ("down_payment", Json::Float(0.0)),
                ("principal", Json::Float(30000.0)),
                ("term_months", Json::Int(6)),
                ("interest_rate_annual", Json::Float(12.0)),
                ("interest_method", Json::from("diminishing")),
                ("processing_fee", Json::Float(j_f64(&q1, "processing_fee"))),
                ("net_proceeds", Json::Float(j_f64(&q1, "net_proceeds"))),
                ("monthly_payment", Json::Float(j_f64(&q1, "monthly_payment"))),
                ("total_interest", Json::Float(j_f64(&q1, "total_interest"))),
                ("total_payable", Json::Float(j_f64(&q1, "total_payable"))),
                ("remaining_balance", Json::Float(rem1)),
                ("purpose", Json::from("Tuition & semester books")),
                ("status", Json::from("active")),
                ("delivery_status", Json::Null),
                ("staff_reviewed_by", Json::from("Marco Reyes")),
                ("board_votes", Json::array()),
                ("rejection_reason", Json::Null),
                ("schedule", Json::Array(sch1)),
                ("created_at", Json::from("2026-08-25T09:30:00.000Z")),
                ("disbursed_at", Json::from("2026-09-01T09:00:00.000Z")),
            ]),
            Json::from_pairs([
                ("id", Json::Int(2)),
                ("loan_number", Json::from("LN-2026-0002")),
                ("member_id", Json::Int(5)),
                ("member_name", Json::from("Sofia Cruz")),
                ("config_id", Json::Int(3)),
                ("config_code", Json::from("APP")),
                ("config_name", Json::from("Appliance & Gadget Loan")),
                ("is_appliance", Json::Bool(true)),
                ("appliance_product_id", Json::Int(1)),
                ("appliance_name", Json::from("FrostFree Inverter Refrigerator 8.2 cu.ft")),
                ("order_id", Json::Int(2)),
                ("cash_price", Json::Float(22490.0)),
                ("down_payment", Json::Float(2490.0)),
                ("principal", Json::Float(20000.0)),
                ("term_months", Json::Int(12)),
                ("interest_rate_annual", Json::Float(10.0)),
                ("interest_method", Json::from("flat")),
                ("processing_fee", Json::Float(300.0)),
                ("net_proceeds", Json::Float(19700.0)),
                ("monthly_payment", Json::Float(1833.33)),
                ("total_interest", Json::Float(2000.0)),
                ("total_payable", Json::Float(22000.0)),
                ("remaining_balance", Json::Float(22000.0)),
                ("purpose", Json::from("Appliance Loan: FrostFree Inverter Refrigerator 8.2 cu.ft")),
                ("status", Json::from("awaiting_comakers")),
                ("delivery_status", Json::from("pending_approval")),
                ("staff_reviewed_by", Json::Null),
                ("board_votes", Json::array()),
                ("rejection_reason", Json::Null),
                ("schedule", Json::array()),
                ("created_at", Json::from("2026-11-28T11:00:00.000Z")),
                ("disbursed_at", Json::Null),
            ]),
            Json::from_pairs([
                ("id", Json::Int(3)),
                ("loan_number", Json::from("LN-2026-0003")),
                ("member_id", Json::Int(3)),
                ("member_name", Json::from("Carla Mendoza")),
                ("config_id", Json::Int(1)),
                ("config_code", Json::from("REG")),
                ("config_name", Json::from("Regular Multi-Purpose Loan")),
                ("is_appliance", Json::Bool(false)),
                ("appliance_product_id", Json::Null),
                ("appliance_name", Json::Null),
                ("order_id", Json::Null),
                ("cash_price", Json::Float(0.0)),
                ("down_payment", Json::Float(0.0)),
                ("principal", Json::Float(65000.0)),
                ("term_months", Json::Int(12)),
                ("interest_rate_annual", Json::Float(12.0)),
                ("interest_method", Json::from("diminishing")),
                ("processing_fee", Json::Float(1300.0)),
                ("net_proceeds", Json::Float(63700.0)),
                ("monthly_payment", Json::Float(5775.17)),
                ("total_interest", Json::Float(4302.04)),
                ("total_payable", Json::Float(69302.04)),
                ("remaining_balance", Json::Float(69302.04)),
                ("purpose", Json::from("Home solar backup installation")),
                ("status", Json::from("pending_board")),
                ("delivery_status", Json::Null),
                ("staff_reviewed_by", Json::from("Marco Reyes")),
                (
                    "board_votes",
                    Json::Array(vec![Json::from_pairs([
                        ("member_id", Json::Int(1)),
                        ("member_name", Json::from("Elena Santos")),
                        ("vote", Json::from("approve")),
                        ("note", Json::from("Good standing & ample CBU.")),
                        ("voted_at", Json::from("2026-11-30T10:00:00.000Z")),
                    ])]),
                ),
                ("rejection_reason", Json::Null),
                ("schedule", Json::array()),
                ("created_at", Json::from("2026-11-27T15:00:00.000Z")),
                ("disbursed_at", Json::Null),
            ]),
        ];

        let co_maker_requests = vec![
            cm_json(1, 1, "LN-2026-0001", 3, "Carla Mendoza", 2, "Marco Reyes", 15000.0, "accepted", Some("Approved co-maker commitment.")),
            cm_json(2, 1, "LN-2026-0001", 3, "Carla Mendoza", 6, "Ramon Torres", 15000.0, "accepted", Some("Happy to co-make.")),
            cm_json(3, 2, "LN-2026-0002", 5, "Sofia Cruz", 3, "Carla Mendoza", 20000.0, "pending", None),
            cm_json(4, 3, "LN-2026-0003", 3, "Carla Mendoza", 2, "Marco Reyes", 32500.0, "accepted", Some("Verified repayment capacity.")),
            cm_json(5, 3, "LN-2026-0003", 3, "Carla Mendoza", 4, "David Lim", 32500.0, "accepted", Some("CBU ratio verified.")),
        ];

        let store_orders = vec![
            Json::from_pairs([
                ("id", Json::Int(1)),
                ("order_number", Json::from("ORD-2026-001")),
                ("member_id", Json::Int(3)),
                ("member_name", Json::from("Carla Mendoza")),
                (
                    "items",
                    Json::Array(vec![
                        Json::from_pairs([
                            ("product_id", Json::Int(6)),
                            ("name", Json::from("Dinorado Premium Rice (25kg Sack)")),
                            ("qty", Json::Int(2)),
                            ("unit_price", Json::Float(1480.0)),
                            ("subtotal", Json::Float(2960.0)),
                            ("appliance_eligible", Json::Bool(false)),
                        ]),
                        Json::from_pairs([
                            ("product_id", Json::Int(7)),
                            ("name", Json::from("Coop Harvest Cooking Oil (5L)")),
                            ("qty", Json::Int(1)),
                            ("unit_price", Json::Float(485.0)),
                            ("subtotal", Json::Float(485.0)),
                            ("appliance_eligible", Json::Bool(false)),
                        ]),
                    ]),
                ),
                ("total_amount", Json::Float(3445.0)),
                ("payment_method", Json::from("savings_deduct")),
                ("fulfillment_type", Json::from("pickup")),
                ("delivery_address", Json::from("Coop Mart Counter")),
                ("status", Json::from("completed")),
                ("loan_id", Json::Null),
                ("created_at", Json::from("2026-11-15T10:30:00.000Z")),
            ]),
            Json::from_pairs([
                ("id", Json::Int(2)),
                ("order_number", Json::from("ORD-2026-002")),
                ("member_id", Json::Int(5)),
                ("member_name", Json::from("Sofia Cruz")),
                (
                    "items",
                    Json::Array(vec![Json::from_pairs([
                        ("product_id", Json::Int(1)),
                        ("name", Json::from("FrostFree Inverter Refrigerator 8.2 cu.ft")),
                        ("qty", Json::Int(1)),
                        ("unit_price", Json::Float(22490.0)),
                        ("subtotal", Json::Float(22490.0)),
                        ("appliance_eligible", Json::Bool(true)),
                    ])]),
                ),
                ("total_amount", Json::Float(22490.0)),
                ("payment_method", Json::from("appliance_loan")),
                ("fulfillment_type", Json::from("delivery")),
                ("delivery_address", Json::from("41 Shaw Blvd, Mandaluyong")),
                ("status", Json::from("awaiting_loan_approval")),
                ("loan_id", Json::Int(2)),
                ("created_at", Json::from("2026-11-28T11:00:00.000Z")),
            ]),
        ];

        let petty_cash = Json::from_pairs([
            ("fund_limit", Json::Float(25000.0)),
            ("balance", Json::Float(18450.0)),
            ("low_threshold", Json::Float(5000.0)),
            ("custodian_name", Json::from("Sofia Cruz")),
            (
                "vouchers",
                Json::Array(vec![
                    Json::from_pairs([
                        ("id", Json::Int(1)),
                        ("voucher_no", Json::from("PCV-2026-011")),
                        ("requested_by_id", Json::Int(2)),
                        ("requested_by_name", Json::from("Marco Reyes")),
                        ("payee", Json::from("Metro Office Depot")),
                        ("category", Json::from("Office Supplies")),
                        ("purpose", Json::from("Loan voucher forms, thermal paper rolls, and toner")),
                        ("amount", Json::Float(3200.0)),
                        ("actual_spent", Json::Float(3150.0)),
                        ("receipt_ref", Json::from("OR-88412")),
                        ("status", Json::from("liquidated")),
                        ("approved_by", Json::from("David Lim")),
                        ("created_at", Json::from("2026-11-10T09:00:00.000Z")),
                    ]),
                    Json::from_pairs([
                        ("id", Json::Int(2)),
                        ("voucher_no", Json::from("PCV-2026-012")),
                        ("requested_by_id", Json::Int(5)),
                        ("requested_by_name", Json::from("Sofia Cruz")),
                        ("payee", Json::from("QuickFix Logistics")),
                        ("category", Json::from("Delivery Fuel")),
                        ("purpose", Json::from("Appliance van fuel & toll for member deliveries")),
                        ("amount", Json::Float(3400.0)),
                        ("actual_spent", Json::Null),
                        ("receipt_ref", Json::from("TMP-9920")),
                        ("status", Json::from("disbursed")),
                        ("approved_by", Json::from("David Lim")),
                        ("created_at", Json::from("2026-11-24T13:20:00.000Z")),
                    ]),
                    Json::from_pairs([
                        ("id", Json::Int(3)),
                        ("voucher_no", Json::from("PCV-2026-013")),
                        ("requested_by_id", Json::Int(5)),
                        ("requested_by_name", Json::from("Sofia Cruz")),
                        ("payee", Json::from("Bayanihan Catering")),
                        ("category", Json::from("Board Meeting")),
                        ("purpose", Json::from("Refreshments for December Board & Credit Committee review")),
                        ("amount", Json::Float(2400.0)),
                        ("actual_spent", Json::Null),
                        ("receipt_ref", Json::from("EST-104")),
                        ("status", Json::from("requested")),
                        ("approved_by", Json::Null),
                        ("created_at", Json::from("2026-12-01T09:10:00.000Z")),
                    ]),
                ]),
            ),
            (
                "replenishments",
                Json::Array(vec![Json::from_pairs([
                    ("id", Json::Int(1)),
                    ("amount", Json::Float(12000.0)),
                    ("by_name", Json::from("David Lim")),
                    ("note", Json::from("November mid-month replenishment")),
                    ("created_at", Json::from("2026-11-05T16:00:00.000Z")),
                ])]),
            ),
        ]);

        let board_resolutions = vec![
            Json::from_pairs([
                ("id", Json::Int(1)),
                ("code", Json::from("RES-2026-01")),
                ("title", Json::from("Adopt 4.5% Annual Share Capital Dividend Target")),
                ("category", Json::from("Dividends & Savings")),
                (
                    "summary",
                    Json::from(
                        "Authorize Treasurer to target a 4.5% annual share capital dividend and 2.5% regular savings interest rate for year-end distribution.",
                    ),
                ),
                ("proposed_by", Json::from("David Lim")),
                ("status", Json::from("passed")),
                (
                    "votes",
                    Json::Array(vec![
                        vote_json(1, "Elena Santos", "approve", "Supports member retention.", "2026-11-12T10:00:00.000Z"),
                        vote_json(4, "David Lim", "approve", "Covered by net surplus.", "2026-11-12T10:05:00.000Z"),
                        vote_json(6, "Ramon Torres", "approve", "Concur.", "2026-11-12T10:20:00.000Z"),
                    ]),
                ),
                ("created_at", Json::from("2026-11-11T09:00:00.000Z")),
            ]),
            Json::from_pairs([
                ("id", Json::Int(2)),
                ("code", Json::from("RES-2026-02")),
                ("title", Json::from("Increase Petty Cash Fund Ceiling from ₱25,000 to ₱35,000")),
                ("category", Json::from("Treasury & Petty Cash")),
                ("summary", Json::from("Expand revolving petty cash fund ceiling to accommodate higher Coop Mart delivery volume.")),
                ("proposed_by", Json::from("Elena Santos")),
                ("status", Json::from("open")),
                ("votes", Json::Array(vec![vote_json(1, "Elena Santos", "approve", "Necessary for Q4 delivery volume.", "2026-11-29T09:30:00.000Z")])),
                ("created_at", Json::from("2026-11-29T09:00:00.000Z")),
            ]),
            Json::from_pairs([
                ("id", Json::Int(3)),
                ("code", Json::from("RES-2026-03")),
                ("title", Json::from("Approve 2026 General Assembly Raffle Budget (₱60,000)")),
                ("category", Json::from("Member Engagement")),
                ("summary", Json::from("Allocate ₱60,000 from Member Welfare Reserve for prizes in the Annual General Assembly Grand Raffle.")),
                ("proposed_by", Json::from("Ramon Torres")),
                ("status", Json::from("open")),
                ("votes", Json::Array(vec![vote_json(6, "Ramon Torres", "approve", "Boosts savings & store patronage.", "2026-11-30T11:00:00.000Z")])),
                ("created_at", Json::from("2026-11-30T10:45:00.000Z")),
            ]),
        ];

        let raffles = vec![
            Json::from_pairs([
                ("id", Json::Int(1)),
                ("title", Json::from("Annual General Assembly Grand Raffle 2026")),
                ("description", Json::from("Every ₱5,000 in Share Capital or Savings earns 1 official raffle stub!")),
                ("draw_date", Json::from("2026-12-20")),
                ("status", Json::from("open")),
                (
                    "prizes",
                    Json::Array(vec![
                        prize_json("Grand Prize", "55\" 4K UHD Google Smart TV", None, None, None),
                        prize_json("2nd Prize", "₱15,000 Savings Credit", None, None, None),
                        prize_json("3rd Prize", "Coop Mart ₱5,000 Grocery Basket", None, None, None),
                    ]),
                ),
                (
                    "tickets",
                    Json::Array(vec![
                        ticket_json(1, "GA26-0001", 1, "Elena Santos", "Share Capital Loyalty", "2026-11-20T09:00:00.000Z"),
                        ticket_json(2, "GA26-0002", 1, "Elena Santos", "Share Capital Loyalty", "2026-11-20T09:00:00.000Z"),
                        ticket_json(3, "GA26-0003", 2, "Marco Reyes", "Early Bird Member", "2026-11-20T09:05:00.000Z"),
                        ticket_json(4, "GA26-0004", 3, "Carla Mendoza", "Store Patronage", "2026-11-20T09:10:00.000Z"),
                        ticket_json(5, "GA26-0005", 3, "Carla Mendoza", "On-Time Loan Payor", "2026-11-20T09:12:00.000Z"),
                        ticket_json(6, "GA26-0006", 4, "David Lim", "Share Capital Loyalty", "2026-11-20T09:15:00.000Z"),
                        ticket_json(7, "GA26-0007", 5, "Sofia Cruz", "Staff Welfare Bonus", "2026-11-20T09:20:00.000Z"),
                        ticket_json(8, "GA26-0008", 6, "Ramon Torres", "Share Capital Loyalty", "2026-11-20T09:25:00.000Z"),
                    ]),
                ),
            ]),
            Json::from_pairs([
                ("id", Json::Int(2)),
                ("title", Json::from("Mid-Year Savers Loyalty Draw")),
                ("description", Json::from("Mid-year appreciation draw for active savers with zero late loan payments.")),
                ("draw_date", Json::from("2026-07-15")),
                ("status", Json::from("completed")),
                (
                    "prizes",
                    Json::Array(vec![
                        prize_json("1st Prize", "₱10,000 Time Deposit Boost", Some("MY26-0004"), Some(3), Some("Carla Mendoza")),
                        prize_json("2nd Prize", "BreezeMax DC Inverter Stand Fan", Some("MY26-0002"), Some(2), Some("Marco Reyes")),
                    ]),
                ),
                (
                    "tickets",
                    Json::Array(vec![
                        ticket_json(1, "MY26-0001", 1, "Elena Santos", "Mid-Year Saver", "2026-07-01T09:00:00.000Z"),
                        ticket_json(2, "MY26-0002", 2, "Marco Reyes", "Mid-Year Saver", "2026-07-01T09:00:00.000Z"),
                        ticket_json(3, "MY26-0003", 6, "Ramon Torres", "Mid-Year Saver", "2026-07-01T09:00:00.000Z"),
                        ticket_json(4, "MY26-0004", 3, "Carla Mendoza", "Mid-Year Saver", "2026-07-01T09:00:00.000Z"),
                    ]),
                ),
            ]),
        ];

        let savings_txns = vec![
            txn_json(
                1,
                3,
                "Carla Mendoza",
                "share_capital",
                "deposit",
                32000.0,
                32000.0,
                "CBU-INIT",
                "Initial & monthly CBU buildup",
                "2026-08-01T09:00:00.000Z",
            ),
            txn_json(
                2,
                3,
                "Carla Mendoza",
                "regular_savings",
                "loan_disbursement",
                29400.0,
                29400.0,
                "LN-2026-0001",
                "Net proceeds credited (fee ₱600)",
                "2026-09-01T09:00:00.000Z",
            ),
            txn_json(
                3,
                3,
                "Carla Mendoza",
                "regular_savings",
                "loan_repayment",
                -5176.45,
                24223.55,
                "LN-2026-0001",
                "Installment #1 payment from savings",
                "2026-10-01T10:15:00.000Z",
            ),
            txn_json(
                4,
                3,
                "Carla Mendoza",
                "regular_savings",
                "loan_repayment",
                -5176.45,
                19047.10,
                "LN-2026-0001",
                "Installment #2 payment from savings",
                "2026-11-01T10:15:00.000Z",
            ),
            txn_json(
                5,
                3,
                "Carla Mendoza",
                "regular_savings",
                "store_purchase",
                -3445.0,
                19800.0,
                "ORD-2026-001",
                "Coop Mart rice & cooking oil",
                "2026-11-15T10:30:00.000Z",
            ),
            txn_json(6, 1, "Elena Santos", "share_capital", "deposit", 85000.0, 85000.0, "CBU-2026", "Share capital contributions", "2026-10-10T09:00:00.000Z"),
            txn_json(7, 2, "Marco Reyes", "regular_savings", "deposit", 26500.0, 26500.0, "SAV-2026", "Payroll savings allocation", "2026-11-05T09:00:00.000Z"),
        ];

        let audit_logs = vec![
            audit_json(1, "Elena Santos", "BOARD_RESOLUTION", "RES-2026-01", "Passed 4.5% dividend target resolution", "2026-11-12T10:20:00.000Z"),
            audit_json(2, "Marco Reyes", "LOAN_REVIEW", "LN-2026-0003", "Endorsed ₱65,000 loan to Board for approval", "2026-11-29T16:10:00.000Z"),
            audit_json(3, "Lia Navarro", "MEMBER_SIGNUP", "COOP-2026-007", "New membership application submitted", "2026-11-29T14:20:00.000Z"),
        ];

        let mut next_ids = BTreeMap::new();
        for (k, v) in [
            ("member", 8),
            ("loan_config", 5),
            ("loan", 4),
            ("co_maker", 6),
            ("product", 9),
            ("order", 3),
            ("voucher", 4),
            ("replenishment", 2),
            ("resolution", 4),
            ("raffle", 3),
            ("ticket", 15),
            ("txn", 8),
            ("audit", 4),
        ] {
            next_ids.insert(k.to_string(), v);
        }

        Self {
            next_ids,
            treasury: Treasury { cash_on_hand: 420000.0, interest_earned: 18450.0, fees_earned: 3250.0, store_revenue: 48920.0, dividends_paid: 12400.0 },
            members,
            loan_configs,
            loans,
            co_maker_requests,
            store_products,
            store_orders,
            petty_cash,
            board_resolutions,
            raffles,
            savings_txns,
            audit_logs,
        }
    }

    fn log_audit(&mut self, actor: &str, action: &str, target: &str, detail: &str) {
        let id = self.next_id("audit");
        self.audit_logs.insert(0, audit_json(id, actor, action, target, detail, &now_iso()));
        if self.audit_logs.len() > 80 {
            self.audit_logs.truncate(80);
        }
    }

    fn record_txn(
        &mut self,
        member_id: i64,
        member_name: &str,
        account_type: &str,
        txn_type: &str,
        amount: f64,
        balance_after: f64,
        reference: &str,
        note: &str,
    ) {
        let id = self.next_id("txn");
        self.savings_txns
            .insert(0, txn_json(id, member_id, member_name, account_type, txn_type, round2(amount), round2(balance_after), reference, note, &now_iso()));
    }

    fn member_by_id(&self, id: i64) -> Option<&Json> {
        self.members.iter().find(|m| j_i64(m, "id") == id)
    }

    fn member_by_id_mut(&mut self, id: i64) -> Option<&mut Json> {
        self.members.iter_mut().find(|m| j_i64(m, "id") == id)
    }

    pub fn member_badges(&self, member_id: i64) -> Json {
        let pending_cm = self.co_maker_requests.iter().filter(|r| j_i64(r, "co_maker_id") == member_id && j_str(r, "status") == "pending").count() as i64;
        let pending_members = self.members.iter().filter(|m| j_str(m, "status") == "pending").count() as i64;
        let pending_staff_loans = self.loans.iter().filter(|l| matches!(j_str(l, "status"), "pending_staff" | "approved")).count() as i64;
        let pending_board_loans = self.loans.iter().filter(|l| j_str(l, "status") == "pending_board").count() as i64;
        let pending_pc = j_arr(&self.petty_cash, "vouchers").iter().filter(|v| matches!(j_str(v, "status"), "requested" | "approved")).count() as i64;
        let open_res = self.board_resolutions.iter().filter(|r| j_str(r, "status") == "open").count() as i64;
        let pending_orders = self.store_orders.iter().filter(|o| matches!(j_str(o, "status"), "pending_fulfillment" | "ready_for_release")).count() as i64;
        Json::from_pairs([
            ("pending_co_maker", Json::Int(pending_cm)),
            ("pending_approvals", Json::Int(pending_members + pending_staff_loans + pending_board_loans + pending_pc)),
            ("pending_board", Json::Int(pending_board_loans + open_res)),
            ("pending_orders", Json::Int(pending_orders)),
        ])
    }

    fn balance_sheet(&self) -> Json {
        let active_members: Vec<&Json> = self.members.iter().filter(|m| j_str(m, "status") == "active").collect();
        let active_loans: Vec<&Json> = self.loans.iter().filter(|l| j_str(l, "status") == "active").collect();
        let loans_receivable: f64 = active_loans.iter().map(|l| j_f64(l, "remaining_balance")).sum();
        let store_inv: f64 = self.store_products.iter().map(|p| j_f64(p, "member_price") * j_f64(p, "stock")).sum();
        let pc_bal = j_f64(&self.petty_cash, "balance");
        let pc_spent: f64 = j_arr(&self.petty_cash, "vouchers")
            .iter()
            .filter(|v| matches!(j_str(v, "status"), "disbursed" | "liquidated"))
            .map(|v| {
                let actual = v.get("actual_spent").and_then(Json::as_f64);
                actual.unwrap_or_else(|| j_f64(v, "amount"))
            })
            .sum();
        let total_assets = round2(self.treasury.cash_on_hand + pc_bal + loans_receivable + store_inv);
        let mem_cbu: f64 = active_members.iter().map(|m| j_f64(m, "share_capital")).sum();
        let mem_sav: f64 = active_members.iter().map(|m| j_f64(m, "regular_savings")).sum();
        let mem_td: f64 = active_members.iter().map(|m| j_f64(m, "time_deposit")).sum();
        let total_liab = round2(mem_cbu + mem_sav + mem_td);
        let net_surplus =
            round2(self.treasury.interest_earned + self.treasury.fees_earned + self.treasury.store_revenue - pc_spent - self.treasury.dividends_paid);
        Json::from_pairs([
            ("active_member_count", Json::Int(active_members.len() as i64)),
            ("active_loan_count", Json::Int(active_loans.len() as i64)),
            ("cash_on_hand", Json::Float(round2(self.treasury.cash_on_hand))),
            ("petty_cash_balance", Json::Float(round2(pc_bal))),
            ("loans_receivable", Json::Float(round2(loans_receivable))),
            ("store_inventory_value", Json::Float(round2(store_inv))),
            ("total_assets", Json::Float(total_assets)),
            ("member_share_capital", Json::Float(round2(mem_cbu))),
            ("member_regular_savings", Json::Float(round2(mem_sav))),
            ("member_time_deposits", Json::Float(round2(mem_td))),
            ("total_liabilities", Json::Float(total_liab)),
            ("interest_earned", Json::Float(round2(self.treasury.interest_earned))),
            ("fees_earned", Json::Float(round2(self.treasury.fees_earned))),
            ("store_revenue", Json::Float(round2(self.treasury.store_revenue))),
            ("petty_cash_spent", Json::Float(round2(pc_spent))),
            ("dividends_paid", Json::Float(round2(self.treasury.dividends_paid))),
            ("net_surplus", Json::Float(net_surplus)),
        ])
    }

    pub fn dashboard_data(&self, member_id: i64) -> Json {
        let member = self.member_by_id(member_id).cloned().unwrap_or_else(Json::object);
        let loan_bal: f64 = self
            .loans
            .iter()
            .filter(|l| j_i64(l, "member_id") == member_id && matches!(j_str(l, "status"), "active" | "approved"))
            .map(|l| j_f64(l, "remaining_balance"))
            .sum();
        let cm_exp: f64 = self
            .co_maker_requests
            .iter()
            .filter(|r| j_i64(r, "co_maker_id") == member_id && j_str(r, "status") == "accepted")
            .map(|r| j_f64(r, "guaranteed_amount"))
            .sum();
        let pending_cm: Vec<Json> =
            self.co_maker_requests.iter().filter(|r| j_i64(r, "co_maker_id") == member_id && j_str(r, "status") == "pending").cloned().collect();
        let my_tickets: i64 = self.raffles.iter().map(|rf| j_arr(rf, "tickets").iter().filter(|t| j_i64(t, "member_id") == member_id).count() as i64).sum();
        let open_res: Vec<Json> = self.board_resolutions.iter().filter(|r| j_str(r, "status") == "open").cloned().collect();
        let recent_txns: Vec<Json> = self.savings_txns.iter().filter(|t| j_i64(t, "member_id") == member_id).take(8).cloned().collect();
        let recent_audit: Vec<Json> = self.audit_logs.iter().take(8).cloned().collect();
        Json::from_pairs([
            ("member", member),
            ("badges", self.member_badges(member_id)),
            ("loan_balance", Json::Float(round2(loan_bal))),
            ("co_maker_exposure", Json::Float(round2(cm_exp))),
            ("pending_co_maker_count", Json::Int(pending_cm.len() as i64)),
            ("pending_co_maker_list", Json::Array(pending_cm)),
            ("my_ticket_count", Json::Int(my_tickets)),
            ("open_resolutions", Json::Array(open_res)),
            ("recent_txns", Json::Array(recent_txns)),
            ("recent_audit", Json::Array(recent_audit)),
        ])
    }

    pub fn balances_data(&self, member_id: i64) -> Json {
        let member = self.member_by_id(member_id).cloned().unwrap_or_else(Json::object);
        let active_loans: Vec<Json> = self
            .loans
            .iter()
            .filter(|l| j_i64(l, "member_id") == member_id && matches!(j_str(l, "status"), "active" | "approved" | "pending_board" | "pending_staff"))
            .cloned()
            .collect();
        let total_loan_bal: f64 = active_loans.iter().map(|l| j_f64(l, "remaining_balance")).sum();
        let cm_liab: f64 = self
            .co_maker_requests
            .iter()
            .filter(|r| j_i64(r, "co_maker_id") == member_id && j_str(r, "status") == "accepted")
            .map(|r| j_f64(r, "guaranteed_amount"))
            .sum();
        let tot_sav = j_f64(&member, "share_capital") + j_f64(&member, "regular_savings") + j_f64(&member, "time_deposit");
        let txns: Vec<Json> = self.savings_txns.iter().filter(|t| j_i64(t, "member_id") == member_id).cloned().collect();
        Json::from_pairs([
            ("member", member),
            ("badges", self.member_badges(member_id)),
            ("active_loans", Json::Array(active_loans)),
            ("total_loan_balance", Json::Float(round2(total_loan_bal))),
            ("co_maker_liability", Json::Float(round2(cm_liab))),
            ("net_equity", Json::Float(round2(tot_sav - total_loan_bal))),
            ("transactions", Json::Array(txns)),
            ("sheet", self.balance_sheet()),
        ])
    }

    pub fn savings_data(&self, member_id: i64) -> Json {
        let member = self.member_by_id(member_id).cloned().unwrap_or_else(Json::object);
        let all_members: Vec<Json> = self.members.iter().filter(|m| j_str(m, "status") == "active").cloned().collect();
        let txns: Vec<Json> = self.savings_txns.iter().filter(|t| j_i64(t, "member_id") == member_id).take(30).cloned().collect();
        Json::from_pairs([
            ("member", member),
            ("badges", self.member_badges(member_id)),
            ("all_members", Json::Array(all_members)),
            ("transactions", Json::Array(txns)),
        ])
    }

    pub fn loan_page_data(&self, member_id: i64) -> Json {
        let member = self.member_by_id(member_id).cloned().unwrap_or_else(Json::object);
        let peers: Vec<Json> = self.members.iter().filter(|m| j_str(m, "status") == "active" && j_i64(m, "id") != member_id).cloned().collect();
        let my_loans: Vec<Json> = self.loans.iter().filter(|l| j_i64(l, "member_id") == member_id).cloned().collect();
        let incoming_cm: Vec<Json> = self.co_maker_requests.iter().filter(|r| j_i64(r, "co_maker_id") == member_id).cloned().collect();
        let appliances: Vec<Json> = self.store_products.iter().filter(|p| j_bool(p, "appliance_eligible")).cloned().collect();
        let app_cfg = self
            .loan_configs
            .iter()
            .find(|c| j_bool(c, "is_appliance") && j_bool(c, "active"))
            .or_else(|| self.loan_configs.first())
            .cloned()
            .unwrap_or_else(Json::object);
        Json::from_pairs([
            ("member", member),
            ("badges", self.member_badges(member_id)),
            ("configs", Json::Array(self.loan_configs.clone())),
            ("peers", Json::Array(peers)),
            ("my_loans", Json::Array(my_loans)),
            ("co_maker_details", Json::Array(self.co_maker_requests.clone())),
            ("incoming_co_maker", Json::Array(incoming_cm)),
            ("appliances", Json::Array(appliances)),
            ("app_cfg", app_cfg),
        ])
    }

    pub fn store_data(&self, member_id: i64) -> Json {
        let member = self.member_by_id(member_id).cloned().unwrap_or_else(Json::object);
        let peers: Vec<Json> = self.members.iter().filter(|m| j_str(m, "status") == "active" && j_i64(m, "id") != member_id).cloned().collect();
        let orders: Vec<Json> = self.store_orders.iter().filter(|o| j_i64(o, "member_id") == member_id).cloned().collect();
        let app_cfg = self
            .loan_configs
            .iter()
            .find(|c| j_bool(c, "is_appliance") && j_bool(c, "active"))
            .or_else(|| self.loan_configs.first())
            .cloned()
            .unwrap_or_else(Json::object);
        Json::from_pairs([
            ("member", member),
            ("badges", self.member_badges(member_id)),
            ("products", Json::Array(self.store_products.clone())),
            ("orders", Json::Array(orders)),
            ("all_orders", Json::Array(self.store_orders.clone())),
            ("peers", Json::Array(peers)),
            ("appliance_config", app_cfg),
        ])
    }

    pub fn raffles_data(&self, member_id: i64) -> Json {
        let actor = self.member_by_id(member_id).cloned().unwrap_or_else(Json::object);
        let active_members: Vec<Json> = self.members.iter().filter(|m| j_str(m, "status") == "active").cloned().collect();
        Json::from_pairs([
            ("actor", actor),
            ("badges", self.member_badges(member_id)),
            ("raffles", Json::Array(self.raffles.clone())),
            ("active_members", Json::Array(active_members)),
        ])
    }

    pub fn approvals_data(&self, member_id: i64) -> Json {
        let actor = self.member_by_id(member_id).cloned().unwrap_or_else(Json::object);
        let pending_members: Vec<Json> = self.members.iter().filter(|m| j_str(m, "status") == "pending").cloned().collect();
        let staff_queue: Vec<Json> = self.loans.iter().filter(|l| matches!(j_str(l, "status"), "pending_staff" | "approved")).cloned().collect();
        let board_queue: Vec<Json> = self.loans.iter().filter(|l| j_str(l, "status") == "pending_board").cloned().collect();
        let awaiting_cm: Vec<Json> = self.loans.iter().filter(|l| j_str(l, "status") == "awaiting_comakers").cloned().collect();
        let pc_queue: Vec<Json> = j_arr(&self.petty_cash, "vouchers").into_iter().filter(|v| matches!(j_str(v, "status"), "requested" | "approved")).collect();
        Json::from_pairs([
            ("actor", actor),
            ("badges", self.member_badges(member_id)),
            ("pending_members", Json::Array(pending_members)),
            ("staff_loan_queue", Json::Array(staff_queue)),
            ("board_loan_queue", Json::Array(board_queue)),
            ("petty_cash_queue", Json::Array(pc_queue)),
            ("awaiting_co_maker_loans", Json::Array(awaiting_cm)),
            ("co_maker_requests", Json::Array(self.co_maker_requests.clone())),
        ])
    }

    pub fn employees_data(&self, member_id: i64) -> Json {
        let actor = self.member_by_id(member_id).cloned().unwrap_or_else(Json::object);
        let employees: Vec<Json> = self.members.iter().filter(|m| j_bool(m, "is_employee")).cloned().collect();
        let all_members: Vec<Json> = self.members.iter().filter(|m| j_str(m, "status") == "active").cloned().collect();
        Json::from_pairs([
            ("actor", actor),
            ("badges", self.member_badges(member_id)),
            ("loan_configs", Json::Array(self.loan_configs.clone())),
            ("employees", Json::Array(employees)),
            ("all_members", Json::Array(all_members)),
            ("store_products", Json::Array(self.store_products.clone())),
            ("audit_logs", Json::Array(self.audit_logs.clone())),
        ])
    }

    pub fn board_data(&self, member_id: i64) -> Json {
        let actor = self.member_by_id(member_id).cloned().unwrap_or_else(Json::object);
        let directors: Vec<Json> = self.members.iter().filter(|m| j_bool(m, "is_director") && j_str(m, "status") == "active").cloned().collect();
        let board_loans: Vec<Json> =
            self.loans.iter().filter(|l| j_str(l, "status") == "pending_board" || !j_arr(l, "board_votes").is_empty()).cloned().collect();
        Json::from_pairs([
            ("actor", actor),
            ("badges", self.member_badges(member_id)),
            ("directors", Json::Array(directors)),
            ("balance_sheet", self.balance_sheet()),
            ("board_loans", Json::Array(board_loans)),
            ("resolutions", Json::Array(self.board_resolutions.clone())),
        ])
    }

    pub fn petty_cash_data(&self, member_id: i64) -> Json {
        let actor = self.member_by_id(member_id).cloned().unwrap_or_else(Json::object);
        Json::from_pairs([("actor", actor), ("badges", self.member_badges(member_id)), ("petty_cash", self.petty_cash.clone())])
    }

    pub fn preview_quote(&self, config_id: i64, principal: f64, term_months: i64, down_payment: f64) -> Option<Json> {
        let cfg = self.loan_configs.iter().find(|c| j_i64(c, "id") == config_id)?;
        let q = compute_quote(cfg, principal, term_months.max(1), down_payment);
        let sch = build_schedule(&q, &today_ymd());
        Some(Json::from_pairs([("quote", q), ("schedule", Json::Array(sch))]))
    }

    fn apply_loan(
        &mut self,
        member_id: i64,
        config_id: i64,
        principal: f64,
        term_months: i64,
        purpose: &str,
        co_maker_ids: &[i64],
        appliance_prod_id: Option<i64>,
        down_payment: f64,
        order_id: Option<i64>,
    ) -> Result<Json, String> {
        let member = self.member_by_id(member_id).cloned().ok_or("Member not found.")?;
        let cfg = self.loan_configs.iter().find(|c| j_i64(c, "id") == config_id).cloned().ok_or("Loan product not found.")?;
        if !j_bool(&cfg, "active") {
            return Err("This loan product is currently disabled.".into());
        }
        let min_amt = j_f64(&cfg, "min_amount");
        let max_amt = j_f64(&cfg, "max_amount");
        let min_term = j_i64(&cfg, "min_term_months");
        let max_term = j_i64(&cfg, "max_term_months");
        if principal < min_amt || principal > max_amt {
            return Err(format!("Loan amount must be between ₱{:.0} and ₱{:.0}.", min_amt, max_amt));
        }
        if term_months < min_term || term_months > max_term {
            return Err(format!("Loan term must be between {} and {} months.", min_term, max_term));
        }
        let min_cbu = round2(principal * j_f64(&cfg, "min_share_capital_ratio"));
        if j_f64(&member, "share_capital") < min_cbu {
            return Err(format!("Insufficient Share Capital (CBU). Need at least ₱{:.2}.", min_cbu));
        }
        let req_cm = j_i64(&cfg, "required_co_makers") as usize;
        let uniq_cm: Vec<i64> = co_maker_ids.iter().copied().filter(|&id| id != member_id).collect();
        if uniq_cm.len() < req_cm {
            return Err(format!("Please select at least {} co-maker(s).", req_cm));
        }
        let mut app_name: Option<String> = None;
        let mut cash_price = 0.0;
        if let Some(pid) = appliance_prod_id {
            let prod = self.store_products.iter().find(|p| j_i64(p, "id") == pid).cloned().ok_or("Appliance product not found.")?;
            if j_i64(&prod, "stock") <= 0 {
                return Err("Selected appliance is out of stock.".into());
            }
            app_name = Some(j_str(&prod, "name").to_string());
            cash_price = j_f64(&prod, "member_price");
        }

        let q = compute_quote(&cfg, principal, term_months, down_payment);
        let id = self.next_id("loan");
        let loan_no = format!("LN-2026-{:04}", id);
        let status = if uniq_cm.is_empty() { "pending_staff" } else { "awaiting_comakers" };
        let final_purpose = if purpose.trim().is_empty() {
            app_name.as_ref().map(|n| format!("Appliance Loan: {}", n)).unwrap_or_else(|| "Member Loan".into())
        } else {
            purpose.trim().to_string()
        };
        let is_app = j_bool(&cfg, "is_appliance") || appliance_prod_id.is_some();

        let loan = Json::from_pairs([
            ("id", Json::Int(id)),
            ("loan_number", Json::from(loan_no.as_str())),
            ("member_id", Json::Int(member_id)),
            ("member_name", Json::from(j_str(&member, "name"))),
            ("config_id", Json::Int(config_id)),
            ("config_code", Json::from(j_str(&cfg, "code"))),
            ("config_name", Json::from(j_str(&cfg, "name"))),
            ("is_appliance", Json::Bool(is_app)),
            ("appliance_product_id", appliance_prod_id.map(Json::Int).unwrap_or(Json::Null)),
            ("appliance_name", app_name.as_deref().map(Json::from).unwrap_or(Json::Null)),
            ("order_id", order_id.map(Json::Int).unwrap_or(Json::Null)),
            ("cash_price", Json::Float(cash_price)),
            ("down_payment", Json::Float(round2(down_payment))),
            ("principal", Json::Float(j_f64(&q, "principal"))),
            ("term_months", Json::Int(term_months)),
            ("interest_rate_annual", Json::Float(j_f64(&q, "interest_rate_annual"))),
            ("interest_method", Json::from(j_str(&q, "interest_method"))),
            ("processing_fee", Json::Float(j_f64(&q, "processing_fee"))),
            ("net_proceeds", Json::Float(j_f64(&q, "net_proceeds"))),
            ("monthly_payment", Json::Float(j_f64(&q, "monthly_payment"))),
            ("total_interest", Json::Float(j_f64(&q, "total_interest"))),
            ("total_payable", Json::Float(j_f64(&q, "total_payable"))),
            ("remaining_balance", Json::Float(j_f64(&q, "total_payable"))),
            ("purpose", Json::from(final_purpose.as_str())),
            ("status", Json::from(status)),
            ("delivery_status", if is_app { Json::from("pending_approval") } else { Json::Null }),
            ("staff_reviewed_by", Json::Null),
            ("board_votes", Json::array()),
            ("rejection_reason", Json::Null),
            ("schedule", Json::array()),
            ("created_at", Json::from(now_iso())),
            ("disbursed_at", Json::Null),
        ]);
        self.loans.insert(0, loan);

        if !uniq_cm.is_empty() {
            let share = round2(principal / uniq_cm.len() as f64);
            for cm_id in uniq_cm {
                let cm_name = self.member_by_id(cm_id).map(|m| j_str(m, "name").to_string()).unwrap_or_else(|| "Member".into());
                let rid = self.next_id("co_maker");
                self.co_maker_requests.insert(0, cm_json(rid, id, &loan_no, member_id, j_str(&member, "name"), cm_id, &cm_name, share, "pending", None));
            }
        }
        self.log_audit(j_str(&member, "name"), "LOAN_APPLY", &loan_no, &format!("Applied for ₱{:.2} {}", principal, j_str(&cfg, "name")));
        Ok(Json::from_pairs([("loan_id", Json::Int(id)), ("loan_number", Json::from(loan_no))]))
    }

    fn respond_co_maker(&mut self, actor_id: i64, request_id: i64, decision: &str, note: &str) -> Result<Json, String> {
        let actor_name = self.member_by_id(actor_id).map(|m| j_str(m, "name").to_string()).ok_or("Member not found.")?;
        let idx = self.co_maker_requests.iter().position(|r| j_i64(r, "id") == request_id).ok_or("Co-maker request not found.")?;
        if j_i64(&self.co_maker_requests[idx], "co_maker_id") != actor_id {
            return Err("This co-maker request is assigned to another member.".into());
        }
        if j_str(&self.co_maker_requests[idx], "status") != "pending" {
            return Err("Already responded to this request.".into());
        }
        let next_st = if decision == "accept" { "accepted" } else { "declined" };
        let loan_id = j_i64(&self.co_maker_requests[idx], "loan_id");
        let loan_no = j_str(&self.co_maker_requests[idx], "loan_number").to_string();
        self.co_maker_requests[idx].insert("status", Json::from(next_st));
        self.co_maker_requests[idx].insert("note", Json::from(if note.trim().is_empty() { "Responded" } else { note.trim() }));
        self.co_maker_requests[idx].insert("responded_at", Json::from(now_iso()));

        // Advance loan status if all co-makers responded
        let all_for_loan: Vec<String> =
            self.co_maker_requests.iter().filter(|r| j_i64(r, "loan_id") == loan_id).map(|r| j_str(r, "status").to_string()).collect();
        if let Some(loan) = self.loans.iter_mut().find(|l| j_i64(l, "id") == loan_id) {
            if all_for_loan.iter().any(|s| s == "declined") {
                loan.insert("status", Json::from("rejected"));
                loan.insert("rejection_reason", Json::from(format!("Co-maker {} declined guarantee.", actor_name)));
            } else if !all_for_loan.is_empty() && all_for_loan.iter().all(|s| s == "accepted") && j_str(loan, "status") == "awaiting_comakers" {
                loan.insert("status", Json::from("pending_staff"));
            }
        }
        self.log_audit(&actor_name, "COMAKER_DECISION", &loan_no, &format!("{} co-maker guarantee", next_st));
        Ok(Json::from_pairs([("ok", Json::Bool(true))]))
    }

    fn disburse_loan(&mut self, actor_id: i64, loan_id: i64) -> Result<Json, String> {
        let actor = self.member_by_id(actor_id).cloned().ok_or("Unauthorized.")?;
        if !j_bool(&actor, "is_employee") && !j_bool(&actor, "is_director") {
            return Err("Staff or Director authorization required.".into());
        }
        let lidx = self.loans.iter().position(|l| j_i64(l, "id") == loan_id).ok_or("Loan not found.")?;
        if j_str(&self.loans[lidx], "status") != "approved" {
            return Err("Only approved loans can be disbursed.".into());
        }
        let borrower_id = j_i64(&self.loans[lidx], "member_id");
        let borrower_name = j_str(&self.loans[lidx], "member_name").to_string();
        let loan_no = j_str(&self.loans[lidx], "loan_number").to_string();
        let is_app = j_bool(&self.loans[lidx], "is_appliance");
        let net_proceeds = j_f64(&self.loans[lidx], "net_proceeds");
        let fee = j_f64(&self.loans[lidx], "processing_fee");
        let app_pid = self.loans[lidx].get("appliance_product_id").and_then(Json::as_i64);
        let order_id = self.loans[lidx].get("order_id").and_then(Json::as_i64);
        let quote_view = self.loans[lidx].clone();
        let sch = build_schedule(&quote_view, &today_ymd());

        self.loans[lidx].insert("status", Json::from("active"));
        self.loans[lidx].insert("disbursed_at", Json::from(now_iso()));
        self.loans[lidx].insert("schedule", Json::Array(sch));
        if is_app {
            self.loans[lidx].insert("delivery_status", Json::from("approved_for_release"));
        }

        self.treasury.fees_earned = round2(self.treasury.fees_earned + fee);
        if is_app {
            if let Some(pid) = app_pid {
                if let Some(p) = self.store_products.iter_mut().find(|p| j_i64(p, "id") == pid) {
                    let cur = j_i64(p, "stock");
                    p.insert("stock", Json::Int((cur - 1).max(0)));
                }
            }
            if let Some(oid) = order_id {
                if let Some(o) = self.store_orders.iter_mut().find(|o| j_i64(o, "id") == oid) {
                    o.insert("status", Json::from("ready_for_release"));
                }
            }
        } else {
            self.treasury.cash_on_hand = round2((self.treasury.cash_on_hand - net_proceeds).max(0.0));
            let new_sav = if let Some(b) = self.member_by_id_mut(borrower_id) {
                let ns = round2(j_f64(b, "regular_savings") + net_proceeds);
                b.insert("regular_savings", Json::Float(ns));
                ns
            } else {
                0.0
            };
            self.record_txn(
                borrower_id,
                &borrower_name,
                "regular_savings",
                "loan_disbursement",
                net_proceeds,
                new_sav,
                &loan_no,
                &format!("Net proceeds credited (fee ₱{:.2})", fee),
            );
        }

        self.log_audit(j_str(&actor, "name"), "LOAN_DISBURSE", &loan_no, &format!("Disbursed loan for {}", borrower_name));
        Ok(Json::from_pairs([("ok", Json::Bool(true))]))
    }

    fn repay_installment(&mut self, member_id: i64, loan_id: i64, source: &str) -> Result<Json, String> {
        let member = self.member_by_id(member_id).cloned().ok_or("Member not found.")?;
        let lidx = self.loans.iter().position(|l| j_i64(l, "id") == loan_id && j_i64(l, "member_id") == member_id).ok_or("Loan not found.")?;
        if j_str(&self.loans[lidx], "status") != "active" {
            return Err("Loan is not active.".into());
        }
        let mut sch = j_arr(&self.loans[lidx], "schedule");
        let next_idx = sch.iter().position(|r| !j_bool(r, "paid")).ok_or("All installments are already paid.")?;
        let due_total = j_f64(&sch[next_idx], "total");
        let interest = j_f64(&sch[next_idx], "interest");
        let inst_no = j_i64(&sch[next_idx], "installment");
        let loan_no = j_str(&self.loans[lidx], "loan_number").to_string();

        if source == "savings" {
            let cur_sav = j_f64(&member, "regular_savings");
            if cur_sav < due_total {
                return Err(format!("Insufficient Regular Savings (need ₱{:.2}).", due_total));
            }
            let new_sav = round2(cur_sav - due_total);
            if let Some(m) = self.member_by_id_mut(member_id) {
                m.insert("regular_savings", Json::Float(new_sav));
                let pts = j_i64(m, "reward_points") + 10;
                m.insert("reward_points", Json::Int(pts));
            }
            self.record_txn(
                member_id,
                j_str(&member, "name"),
                "regular_savings",
                "loan_repayment",
                -due_total,
                new_sav,
                &loan_no,
                &format!("Installment #{} payment from savings", inst_no),
            );
        } else {
            self.treasury.cash_on_hand = round2(self.treasury.cash_on_hand + due_total);
            if let Some(m) = self.member_by_id_mut(member_id) {
                let pts = j_i64(m, "reward_points") + 10;
                m.insert("reward_points", Json::Int(pts));
            }
        }
        self.treasury.interest_earned = round2(self.treasury.interest_earned + interest);

        sch[next_idx].insert("paid", Json::Bool(true));
        sch[next_idx].insert("paid_at", Json::from(now_iso()));
        let remaining: f64 = sch.iter().filter(|r| !j_bool(r, "paid")).map(|r| j_f64(r, "total")).sum();
        let all_paid = sch.iter().all(|r| j_bool(r, "paid"));
        self.loans[lidx].insert("schedule", Json::Array(sch));
        self.loans[lidx].insert("remaining_balance", Json::Float(round2(remaining)));
        if all_paid {
            self.loans[lidx].insert("status", Json::from("paid"));
        }
        self.log_audit(j_str(&member, "name"), "LOAN_REPAYMENT", &loan_no, &format!("Paid installment #{} (₱{:.2})", inst_no, due_total));
        Ok(Json::from_pairs([("ok", Json::Bool(true))]))
    }
}

impl Store {
    pub fn open(db: Connection, live: LiveHub, session: Session, samples: bool) -> Result<Self, String> {
        let kept = db.scalar_string("SELECT data FROM coop_store WHERE id = 1", &[])?;
        let state = match kept {
            Some(text) => Coop::from_json(&Json::parse(&text).map_err(|e| e.to_string())?).ok_or("coop_store isn't what this app wrote")?,
            None => Coop::seed(),
        };
        let store = Self { state: Arc::new(Mutex::new(state)), db, live, session, samples };
        store.persist();
        Ok(store)
    }

    fn persist(&self) {
        if let Ok(st) = self.state.lock() {
            let sql = "INSERT INTO coop_store (id, data) VALUES (1, ?) ON CONFLICT(id) DO UPDATE SET data = excluded.data";
            if let Err(e) = self.db.execute(sql, &[st.to_json().to_json_string().into()]) {
                eprintln!("BayaniCoop couldn't save: {e}");
            }
        }
        // (every open page shows what changed)
        self.live.publish("coop", Json::object());
    }

    /// The signed-in member, also one whose application waits.
    pub fn resolve_member(&self, req: &Request) -> Option<Json> {
        let st = self.state.lock().ok()?;
        match req.acting_as() {
            // (Studio's Account Impersonation, on a developer's computer, says an email)
            Some(email) => st.members.iter().find(|m| j_str(m, "email") == email).cloned(),
            None => st.member_by_id(self.session.user(req)?).cloned(),
        }
    }

    /// Everybody who may sign in.
    pub fn accounts(&self) -> Vec<Json> {
        self.read(|c| c.members.iter().filter(|m| j_str(m, "status") == "active").cloned().collect())
    }

    fn require_active_member(&self, req: &Request) -> Option<Json> {
        self.resolve_member(req).filter(|m| j_str(m, "status") == "active")
    }

    /// Reads for a member.
    pub fn read<T>(&self, f: impl FnOnce(&Coop) -> T) -> T {
        f(&self.state.lock().unwrap_or_else(|e| e.into_inner()))
    }

    pub fn switch_demo(&self, email: &str) -> Result<Json, RpcError> {
        if !self.samples {
            return Err(RpcError::forbidden("Only in the demo"));
        }
        let email = email.trim().to_lowercase();
        let st = self.state.lock().map_err(|_| RpcError::internal("Lock poisoned"))?;
        // (whoever signed up has a password of their own)
        let sample = |m: &&Json| j_str(m, "email").eq_ignore_ascii_case(&email) && m.get("password_hash").and_then(Json::as_str).is_none();
        let mem = st.members.iter().find(sample).ok_or_else(|| RpcError::not_found("Demo account not found."))?;
        let id = j_i64(mem, "id");
        self.session.sign_in(id)?;
        Ok(Json::from(if j_str(mem, "status") == "active" { "/" } else { "/pending" }))
    }

    pub fn sign_in(&self, email: &str, pw: &str) -> Result<Json, RpcError> {
        let email = email.trim().to_lowercase();
        let st = self.state.lock().map_err(|_| RpcError::internal("Lock poisoned"))?;
        let mem =
            st.members.iter().find(|m| j_str(m, "email").eq_ignore_ascii_case(&email)).ok_or_else(|| RpcError::unauthorized("Invalid email or password."))?;
        // (the members the demo starts with have one password, which is none in production without DEMO_LOGIN=on)
        let right = match mem.get("password_hash").and_then(Json::as_str) {
            Some(hash) => verify_password(pw, hash),
            None => self.samples && pw == SAMPLE_PASSWORD,
        };
        if !right {
            return Err(RpcError::unauthorized("Invalid email or password."));
        }
        let id = j_i64(mem, "id");
        self.session.sign_in(id)?;
        Ok(Json::from(if j_str(mem, "status") == "active" { "/" } else { "/pending" }))
    }

    pub fn sign_up(&self, name: &str, email: &str, phone: &str, dept: &str, addr: &str, pledge: f64, pw: &str) -> Result<Json, RpcError> {
        let name = name.trim().to_string();
        let email = email.trim().to_lowercase();
        let phone = phone.trim().to_string();
        let dept = dept.trim().to_string();
        let addr = addr.trim().to_string();
        let pledge = pledge.max(500.0);
        let pw = pw.to_string();
        if name.is_empty() || !email.contains('@') || pw.len() < 4 {
            return Err(RpcError::bad_request("Please provide full name, valid email, and password (min 4 chars)."));
        }
        let mut st = self.state.lock().map_err(|_| RpcError::internal("Lock poisoned"))?;
        if st.members.iter().any(|m| j_str(m, "email").eq_ignore_ascii_case(&email)) {
            return Err(RpcError::bad_request("An account with that email already exists."));
        }
        let id = st.next_id("member");
        let code = format!("COOP-2026-{:03}", id);
        let mut m =
            member_json(id, &code, &name, &email, &phone, &dept, &addr, "pending", false, "none", 0.0, false, "none", 0.0, 0.0, 0.0, 0, pledge, &now_iso());
        m.insert("password_hash", Json::from(hash_password(&pw, 100_000)?));
        st.members.push(m);
        st.log_audit(&name, "MEMBER_SIGNUP", &code, &format!("Submitted membership application (pledge ₱{:.0})", pledge));
        drop(st);
        self.persist();
        self.session.sign_in(id)?;
        Ok(Json::from("/pending"))
    }

    pub fn sign_out(&self) -> Result<Json, RpcError> {
        self.session.sign_out();
        Ok(Json::from("/login"))
    }

    pub fn respond_dash_co_maker(&self, req: &Request, rid: i64, dec: &str) -> Result<Json, RpcError> {
        let Some(m) = self.require_active_member(req) else {
            return Err(refused("Sign in required."));
        };
        let mut st = self.state.lock().map_err(|_| RpcError::internal("Lock"))?;
        st.respond_co_maker(j_i64(&m, "id"), rid, dec, "Responded from dashboard").map_err(refused)?;
        let res = st.dashboard_data(j_i64(&m, "id"));
        drop(st);
        self.persist();
        Ok(res)
    }

    pub fn savings_deposit(&self, req: &Request, target: i64, acct: &str, amount: f64, note: &str) -> Result<Json, RpcError> {
        let Some(m) = self.require_active_member(req) else {
            return Err(refused("Sign in required."));
        };
        let actor_id = j_i64(&m, "id");
        let staff = j_bool(&m, "is_employee") || j_bool(&m, "is_director");
        let target_id = if staff { target } else { actor_id };
        let amt = round2(amount);
        if amt < 100.0 {
            return Err(refused("Minimum deposit is ₱100."));
        }
        let field = match acct {
            "share_capital" => "share_capital",
            "time_deposit" => "time_deposit",
            _ => "regular_savings",
        };
        let mut st = self.state.lock().map_err(|_| RpcError::internal("Lock"))?;
        let (tname, new_bal) = {
            let Some(tm) = st.member_by_id_mut(target_id) else {
                return Err(refused("Target member not found."));
            };
            let nb = round2(j_f64(tm, field) + amt);
            tm.insert(field, Json::Float(nb));
            let pts = j_i64(tm, "reward_points") + (amt / 1000.0).floor() as i64 * 5;
            tm.insert("reward_points", Json::Int(pts));
            (j_str(tm, "name").to_string(), nb)
        };
        st.treasury.cash_on_hand = round2(st.treasury.cash_on_hand + amt);
        let ref_no = format!("DEP-{:04}", st.next_ids.get("txn").copied().unwrap_or(1));
        let note_clean = if note.trim().is_empty() { "Savings deposit" } else { note.trim() };
        st.record_txn(target_id, &tname, acct, "deposit", amt, new_bal, &ref_no, note_clean);
        st.log_audit(j_str(&m, "name"), "SAVINGS_DEPOSIT", &ref_no, &format!("Deposited ₱{:.2} into {} ({})", amt, tname, acct));
        let out = st.savings_data(actor_id);
        drop(st);
        self.persist();
        Ok(out)
    }

    pub fn savings_withdraw(&self, req: &Request, acct: &str, amount: f64, note: &str) -> Result<Json, RpcError> {
        let Some(m) = self.require_active_member(req) else {
            return Err(refused("Sign in required."));
        };
        let actor_id = j_i64(&m, "id");
        let amt = round2(amount);
        if amt < 100.0 {
            return Err(refused("Minimum withdrawal is ₱100."));
        }
        let field = match acct {
            "share_capital" => "share_capital",
            "time_deposit" => "time_deposit",
            _ => "regular_savings",
        };
        let mut st = self.state.lock().map_err(|_| RpcError::internal("Lock"))?;
        let cur = st.member_by_id(actor_id).map(|x| j_f64(x, field)).unwrap_or(0.0);
        let min_retain = if acct == "share_capital" { 1000.0 } else { 0.0 };
        if cur - amt < min_retain {
            return Err(refused(&format!("Insufficient balance (minimum retained ₱{:.0}).", min_retain)));
        }
        let new_bal = round2(cur - amt);
        if let Some(tm) = st.member_by_id_mut(actor_id) {
            tm.insert(field, Json::Float(new_bal));
        }
        st.treasury.cash_on_hand = round2((st.treasury.cash_on_hand - amt).max(0.0));
        let ref_no = format!("WDR-{:04}", st.next_ids.get("txn").copied().unwrap_or(1));
        let note_clean = if note.trim().is_empty() { "Member withdrawal" } else { note.trim() };
        st.record_txn(actor_id, j_str(&m, "name"), acct, "withdrawal", -amt, new_bal, &ref_no, note_clean);
        st.log_audit(j_str(&m, "name"), "SAVINGS_WITHDRAW", &ref_no, &format!("Withdrew ₱{:.2} from {}", amt, acct));
        let out = st.savings_data(actor_id);
        drop(st);
        self.persist();
        Ok(out)
    }

    pub fn savings_transfer(&self, req: &Request, from_a: &str, to_a: &str, amount: f64) -> Result<Json, RpcError> {
        let Some(m) = self.require_active_member(req) else {
            return Err(refused("Sign in required."));
        };
        let actor_id = j_i64(&m, "id");
        let amt = round2(amount);
        if from_a == to_a {
            return Err(refused("Source and destination accounts must differ."));
        }
        if amt < 100.0 {
            return Err(refused("Minimum transfer is ₱100."));
        }
        let f_key = acct_field(from_a);
        let t_key = acct_field(to_a);
        let mut st = self.state.lock().map_err(|_| RpcError::internal("Lock"))?;
        let cur_from = st.member_by_id(actor_id).map(|x| j_f64(x, f_key)).unwrap_or(0.0);
        let min_retain = if from_a == "share_capital" { 1000.0 } else { 0.0 };
        if cur_from - amt < min_retain {
            return Err(refused("Insufficient funds in source account."));
        }
        let (nf, nt) = {
            let tm = st.member_by_id_mut(actor_id).unwrap();
            let nf = round2(j_f64(tm, f_key) - amt);
            let nt = round2(j_f64(tm, t_key) + amt);
            tm.insert(f_key, Json::Float(nf));
            tm.insert(t_key, Json::Float(nt));
            (nf, nt)
        };
        let ref_no = format!("TRF-{:04}", st.next_ids.get("txn").copied().unwrap_or(1));
        st.record_txn(actor_id, j_str(&m, "name"), from_a, "transfer_out", -amt, nf, &ref_no, &format!("Transfer to {}", to_a));
        st.record_txn(actor_id, j_str(&m, "name"), to_a, "transfer_in", amt, nt, &ref_no, &format!("Transfer from {}", from_a));
        st.log_audit(j_str(&m, "name"), "SAVINGS_TRANSFER", &ref_no, &format!("Transferred ₱{:.2} from {} to {}", amt, from_a, to_a));
        let out = st.savings_data(actor_id);
        drop(st);
        self.persist();
        Ok(out)
    }

    pub fn savings_post_dividends(&self, req: &Request, sav_pct: f64, cbu_pct: f64) -> Result<Json, RpcError> {
        let Some(m) = self.require_active_member(req) else {
            return Err(refused("Sign in required."));
        };
        if !j_bool(&m, "is_employee") && !j_bool(&m, "is_director") {
            return Err(refused("Staff or Director authorization required."));
        }
        let sav_pct = sav_pct.max(0.0);
        let cbu_pct = cbu_pct.max(0.0);
        let mut st = self.state.lock().map_err(|_| RpcError::internal("Lock"))?;
        let mut total_posted = 0.0;
        let mut credits = Vec::new();
        for mem in &mut st.members {
            if j_str(mem, "status") != "active" {
                continue;
            }
            let id = j_i64(mem, "id");
            let name = j_str(mem, "name").to_string();
            let sav_int = round2(j_f64(mem, "regular_savings") * (sav_pct / 100.0));
            let cbu_div = round2(j_f64(mem, "share_capital") * (cbu_pct / 100.0));
            if sav_int > 0.0 {
                let ns = round2(j_f64(mem, "regular_savings") + sav_int);
                mem.insert("regular_savings", Json::Float(ns));
                total_posted += sav_int;
                credits.push((id, name.clone(), "regular_savings", "interest", sav_int, ns, format!("Savings interest ({}%)", sav_pct)));
            }
            if cbu_div > 0.0 {
                let nc = round2(j_f64(mem, "share_capital") + cbu_div);
                mem.insert("share_capital", Json::Float(nc));
                total_posted += cbu_div;
                credits.push((id, name, "share_capital", "dividend", cbu_div, nc, format!("CBU dividend ({}%)", cbu_pct)));
            }
        }
        for (id, name, acct, tt, amt, bal, note) in credits {
            st.record_txn(id, &name, acct, tt, amt, bal, "DIV-2026", &note);
        }
        st.treasury.dividends_paid = round2(st.treasury.dividends_paid + total_posted);
        st.log_audit(j_str(&m, "name"), "POST_DIVIDENDS", "DIV-2026", &format!("Posted ₱{:.2} total interest & dividends", total_posted));
        let out = Json::Array(vec![Json::Float(round2(total_posted)), st.savings_data(j_i64(&m, "id"))]);
        drop(st);
        self.persist();
        Ok(out)
    }

    pub fn loans_quote(&self, req: &Request, cid: i64, prin: f64, term: i64) -> Result<Json, RpcError> {
        if self.require_active_member(req).is_none() {
            return Ok(Json::Null);
        }
        let st = self.state.lock().map_err(|_| RpcError::internal("Lock"))?;
        Ok(st.preview_quote(cid, prin, term, 0.0).unwrap_or(Json::Null))
    }

    pub fn loans_apply(&self, req: &Request, cid: i64, prin: f64, term: i64, purpose: &str, cm_ids: Vec<i64>) -> Result<Json, RpcError> {
        let Some(m) = self.require_active_member(req) else {
            return Err(refused("Sign in required."));
        };
        let mut st = self.state.lock().map_err(|_| RpcError::internal("Lock"))?;
        let loan = st.apply_loan(j_i64(&m, "id"), cid, prin, term, purpose, &cm_ids, None, 0.0, None).map_err(refused)?;
        let res = Json::Array(vec![loan["loan_number"].clone(), st.loan_page_data(j_i64(&m, "id"))]);
        drop(st);
        self.persist();
        Ok(res)
    }

    pub fn loans_co_maker_decision(&self, req: &Request, rid: i64, dec: &str, note: &str) -> Result<Json, RpcError> {
        let Some(m) = self.require_active_member(req) else {
            return Err(refused("Sign in required."));
        };
        let mut st = self.state.lock().map_err(|_| RpcError::internal("Lock"))?;
        st.respond_co_maker(j_i64(&m, "id"), rid, dec, note).map_err(refused)?;
        let res = st.loan_page_data(j_i64(&m, "id"));
        drop(st);
        self.persist();
        Ok(res)
    }

    pub fn loans_repay(&self, req: &Request, lid: i64, src: &str) -> Result<Json, RpcError> {
        let Some(m) = self.require_active_member(req) else {
            return Err(refused("Sign in required."));
        };
        let mut st = self.state.lock().map_err(|_| RpcError::internal("Lock"))?;
        st.repay_installment(j_i64(&m, "id"), lid, src).map_err(refused)?;
        let res = st.loan_page_data(j_i64(&m, "id"));
        drop(st);
        self.persist();
        Ok(res)
    }

    pub fn get_appliance_quote(&self, req: &Request, cid: i64, prin: f64, term: i64, dp: f64) -> Result<Json, RpcError> {
        if self.require_active_member(req).is_none() {
            return Ok(Json::Null);
        }
        let st = self.state.lock().map_err(|_| RpcError::internal("Lock"))?;
        Ok(st.preview_quote(cid, prin, term, dp).unwrap_or(Json::Null))
    }

    pub fn submit_appliance_loan(&self, req: &Request, cid: i64, pid: i64, prin: f64, term: i64, dp: f64, cm_ids: Vec<i64>) -> Result<Json, RpcError> {
        let Some(m) = self.require_active_member(req) else {
            return Err(refused("Sign in required."));
        };
        let mut st = self.state.lock().map_err(|_| RpcError::internal("Lock"))?;
        let loan = st.apply_loan(j_i64(&m, "id"), cid, prin, term, "", &cm_ids, Some(pid), dp, None).map_err(refused)?;
        let res = Json::Array(vec![loan["loan_number"].clone(), st.loan_page_data(j_i64(&m, "id"))]);
        drop(st);
        self.persist();
        Ok(res)
    }

    pub fn submit_appliance_delivery(&self, req: &Request, lid: i64) -> Result<Json, RpcError> {
        let Some(m) = self.require_active_member(req) else {
            return Err(refused("Sign in required."));
        };
        if !j_bool(&m, "is_employee") && !j_bool(&m, "is_director") {
            return Err(refused("Staff required."));
        }
        let mut st = self.state.lock().map_err(|_| RpcError::internal("Lock"))?;
        if let Some(l) = st.loans.iter_mut().find(|x| j_i64(x, "id") == lid) {
            l.insert("delivery_status", Json::from("delivered"));
            let ln = j_str(l, "loan_number").to_string();
            st.log_audit(j_str(&m, "name"), "APPLIANCE_DELIVERED", &ln, "Marked appliance delivered & released");
        }
        let out = st.loan_page_data(j_i64(&m, "id"));
        drop(st);
        self.persist();
        Ok(out)
    }

    pub fn submit_store_order(
        &self,
        req: &Request,
        items_in: Vec<Json>,
        pay: &str,
        ful: &str,
        addr: &str,
        term: i64,
        dp: f64,
        cm_ids: Vec<i64>,
    ) -> Result<Json, RpcError> {
        let Some(m) = self.require_active_member(req) else {
            return Err(refused("Sign in required."));
        };
        let mid = j_i64(&m, "id");
        if items_in.is_empty() {
            return Err(refused("Cart is empty."));
        }

        let mut st = self.state.lock().map_err(|_| RpcError::internal("Lock"))?;
        let mut order_items = Vec::new();
        let mut total = 0.0;
        for it in &items_in {
            let pid = j_i64(it, "product_id");
            let qty = j_i64(it, "qty").max(1);
            let Some(p) = st.store_products.iter().find(|x| j_i64(x, "id") == pid).cloned() else {
                return Err(refused("Product not found."));
            };
            if j_i64(&p, "stock") < qty {
                return Err(refused(&format!("Insufficient stock for {}.", j_str(&p, "name"))));
            }
            let up = j_f64(&p, "member_price");
            let sub = round2(up * qty as f64);
            total += sub;
            order_items.push(Json::from_pairs([
                ("product_id", Json::Int(pid)),
                ("name", Json::from(j_str(&p, "name"))),
                ("qty", Json::Int(qty)),
                ("unit_price", Json::Float(up)),
                ("subtotal", Json::Float(sub)),
                ("appliance_eligible", Json::Bool(j_bool(&p, "appliance_eligible"))),
            ]));
        }
        total = round2(total);

        let oid = st.next_id("order");
        let ono = format!("ORD-2026-{:03}", oid);
        let mut loan_id_out: Option<i64> = None;
        let mut loan_no_out = String::new();
        let order_status = if pay == "appliance_loan" {
            let pid = j_i64(&order_items[0], "product_id");
            let app_cfg_id = st.loan_configs.iter().find(|c| j_bool(c, "is_appliance") && j_bool(c, "active")).map(|c| j_i64(c, "id")).unwrap_or(3);
            let financed = (total - dp).max(1000.0);
            match st.apply_loan(mid, app_cfg_id, financed, term, "", &cm_ids, Some(pid), dp, Some(oid)) {
                Ok(lr) => {
                    loan_id_out = lr.get("loan_id").and_then(Json::as_i64);
                    loan_no_out = j_str(&lr, "loan_number").to_string();
                    "awaiting_loan_approval"
                }
                Err(e) => return Err(refused(&e)),
            }
        } else {
            if pay == "savings_deduct" {
                let cur_sav = st.member_by_id(mid).map(|x| j_f64(x, "regular_savings")).unwrap_or(0.0);
                if cur_sav < total {
                    return Err(refused(&format!("Insufficient Regular Savings (need ₱{:.2}).", total)));
                }
                let ns = round2(cur_sav - total);
                if let Some(mem) = st.member_by_id_mut(mid) {
                    mem.insert("regular_savings", Json::Float(ns));
                    let pts = j_i64(mem, "reward_points") + (total / 200.0).floor() as i64;
                    mem.insert("reward_points", Json::Int(pts));
                }
                st.record_txn(mid, j_str(&m, "name"), "regular_savings", "store_purchase", -total, ns, &ono, "Coop Mart store purchase");
            }
            for it in &order_items {
                let pid = j_i64(it, "product_id");
                let qty = j_i64(it, "qty");
                if let Some(p) = st.store_products.iter_mut().find(|x| j_i64(x, "id") == pid) {
                    let cur = j_i64(p, "stock");
                    p.insert("stock", Json::Int((cur - qty).max(0)));
                }
            }
            st.treasury.store_revenue = round2(st.treasury.store_revenue + total);
            "pending_fulfillment"
        };

        let ord = Json::from_pairs([
            ("id", Json::Int(oid)),
            ("order_number", Json::from(ono.as_str())),
            ("member_id", Json::Int(mid)),
            ("member_name", Json::from(j_str(&m, "name"))),
            ("items", Json::Array(order_items)),
            ("total_amount", Json::Float(total)),
            ("payment_method", Json::from(pay)),
            ("fulfillment_type", Json::from(ful)),
            ("delivery_address", Json::from(if ful == "delivery" { addr } else { "Coop Mart Counter" })),
            ("status", Json::from(order_status)),
            ("loan_id", loan_id_out.map(Json::Int).unwrap_or(Json::Null)),
            ("created_at", Json::from(now_iso())),
        ]);
        st.store_orders.insert(0, ord);
        st.log_audit(j_str(&m, "name"), "STORE_ORDER", &ono, &format!("Placed store order ₱{:.2} ({})", total, pay));
        let out = Json::Array(vec![Json::from(ono), Json::from(loan_no_out), st.store_data(mid)]);
        drop(st);
        self.persist();
        Ok(out)
    }

    pub fn submit_store_order_status(&self, req: &Request, oid: i64, next: &str) -> Result<Json, RpcError> {
        let Some(m) = self.require_active_member(req) else {
            return Err(refused("Sign in required."));
        };
        if !j_bool(&m, "is_employee") && !j_bool(&m, "is_director") {
            return Err(refused("Staff required."));
        }
        let mut st = self.state.lock().map_err(|_| RpcError::internal("Lock"))?;
        if let Some(o) = st.store_orders.iter_mut().find(|x| j_i64(x, "id") == oid) {
            o.insert("status", Json::from(next));
            let ono = j_str(o, "order_number").to_string();
            st.log_audit(j_str(&m, "name"), "STORE_FULFILL", &ono, &format!("Updated order status to {}", next));
        }
        let out = st.store_data(j_i64(&m, "id"));
        drop(st);
        self.persist();
        Ok(out)
    }

    pub fn submit_new_raffle_campaign(&self, req: &Request, title: &str, desc: &str, ddate: &str, ptext: &str) -> Result<Json, RpcError> {
        let Some(m) = self.require_active_member(req) else {
            return Err(refused("Sign in required."));
        };
        if !j_bool(&m, "is_employee") && !j_bool(&m, "is_director") {
            return Err(refused("Staff required."));
        }
        let title = title.trim();
        let desc = desc.trim();
        let ddate = ddate.trim();
        if title.is_empty() {
            return Err(refused("Campaign title is required."));
        }
        let mut prizes = Vec::new();
        for (i, line) in ptext.lines().map(str::trim).filter(|l| !l.is_empty()).enumerate() {
            let (tier, pname) = match line.split_once(':') {
                Some((a, b)) => (a.trim().to_string(), b.trim().to_string()),
                None => (format!("Prize #{}", i + 1), line.to_string()),
            };
            prizes.push(prize_json(&tier, &pname, None, None, None));
        }
        if prizes.is_empty() {
            prizes.push(prize_json("Grand Prize", "Cooperative Cash Prize", None, None, None));
        }
        let mut st = self.state.lock().map_err(|_| RpcError::internal("Lock"))?;
        let id = st.next_id("raffle");
        let rf = Json::from_pairs([
            ("id", Json::Int(id)),
            ("title", Json::from(title)),
            ("description", Json::from(if desc.is_empty() { "Member loyalty raffle draw" } else { desc })),
            ("draw_date", Json::from(ddate)),
            ("status", Json::from("open")),
            ("prizes", Json::Array(prizes)),
            ("tickets", Json::array()),
        ]);
        st.raffles.insert(0, rf);
        st.log_audit(j_str(&m, "name"), "RAFFLE_CREATE", title, "Launched new raffle campaign");
        let out = Json::Array(vec![Json::Int(id), st.raffles_data(j_i64(&m, "id"))]);
        drop(st);
        self.persist();
        Ok(out)
    }

    pub fn submit_raffle_tickets(&self, req: &Request, cid: i64, tid: i64, cnt: i64, reason: &str) -> Result<Json, RpcError> {
        let Some(m) = self.require_active_member(req) else {
            return Err(refused("Sign in required."));
        };
        if !j_bool(&m, "is_employee") && !j_bool(&m, "is_director") {
            return Err(refused("Staff required."));
        }
        let cnt = cnt.clamp(1, 25);
        let mut st = self.state.lock().map_err(|_| RpcError::internal("Lock"))?;
        let tname = st.member_by_id(tid).map(|x| j_str(x, "name").to_string()).ok_or_else(|| RpcError::not_found("Member not found."))?;
        let mut new_tix = Vec::new();
        for _ in 0..cnt {
            let nid = st.next_id("ticket");
            let tno = format!("RF{}-{:04}", cid, nid);
            new_tix.push(ticket_json(nid, &tno, tid, &tname, reason, &now_iso()));
        }
        if let Some(rf) = st.raffles.iter_mut().find(|r| j_i64(r, "id") == cid) {
            let mut existing = j_arr(rf, "tickets");
            existing.extend(new_tix);
            rf.insert("tickets", Json::Array(existing));
        }
        st.log_audit(j_str(&m, "name"), "RAFFLE_TICKETS", &tname, &format!("Issued {} raffle ticket(s)", cnt));
        let out = Json::Array(vec![Json::Int(cnt), st.raffles_data(j_i64(&m, "id"))]);
        drop(st);
        self.persist();
        Ok(out)
    }

    pub fn submit_raffle_bulk_tickets(&self, req: &Request, cid: i64, per: f64) -> Result<Json, RpcError> {
        let Some(m) = self.require_active_member(req) else {
            return Err(refused("Sign in required."));
        };
        if !j_bool(&m, "is_employee") && !j_bool(&m, "is_director") {
            return Err(refused("Staff required."));
        }
        let per = per.max(1000.0);
        let mut st = self.state.lock().map_err(|_| RpcError::internal("Lock"))?;
        let active: Vec<(i64, String, f64)> = st
            .members
            .iter()
            .filter(|x| j_str(x, "status") == "active")
            .map(|x| (j_i64(x, "id"), j_str(x, "name").to_string(), j_f64(x, "share_capital") + j_f64(x, "regular_savings")))
            .collect();
        let mut added = Vec::new();
        for (id, name, bal) in active {
            let qty = ((bal / per).floor() as i64).clamp(1, 5);
            for _ in 0..qty {
                let nid = st.next_id("ticket");
                let tno = format!("BK{}-{:04}", cid, nid);
                added.push(ticket_json(nid, &tno, id, &name, "Bulk Savings Loyalty", &now_iso()));
            }
        }
        let total_issued = added.len() as i64;
        if let Some(rf) = st.raffles.iter_mut().find(|r| j_i64(r, "id") == cid) {
            let mut existing = j_arr(rf, "tickets");
            existing.extend(added);
            rf.insert("tickets", Json::Array(existing));
        }
        st.log_audit(j_str(&m, "name"), "RAFFLE_BULK", &format!("Campaign #{}", cid), &format!("Bulk-issued {} tickets", total_issued));
        let out = Json::Array(vec![Json::Int(total_issued), st.raffles_data(j_i64(&m, "id"))]);
        drop(st);
        self.persist();
        Ok(out)
    }

    pub fn submit_raffle_draw(&self, req: &Request, cid: i64, pidx: i64) -> Result<Json, RpcError> {
        let Some(m) = self.require_active_member(req) else {
            return Err(refused("Sign in required."));
        };
        if !j_bool(&m, "is_employee") && !j_bool(&m, "is_director") {
            return Err(refused("Staff required."));
        }
        let pidx = pidx as usize;
        let mut st = self.state.lock().map_err(|_| RpcError::internal("Lock"))?;
        let Some(ridx) = st.raffles.iter().position(|r| j_i64(r, "id") == cid) else {
            return Err(refused("Campaign not found."));
        };
        let tickets = j_arr(&st.raffles[ridx], "tickets");
        let mut prizes = j_arr(&st.raffles[ridx], "prizes");
        if pidx >= prizes.len() {
            return Err(refused("Prize index out of range."));
        }
        if !j_str(&prizes[pidx], "winner_ticket_no").is_empty() {
            return Err(refused("Prize already drawn."));
        }
        let used: Vec<String> = prizes
            .iter()
            .filter_map(|p| {
                let t = j_str(p, "winner_ticket_no");
                if t.is_empty() { None } else { Some(t.to_string()) }
            })
            .collect();
        let pool: Vec<&Json> = tickets.iter().filter(|t| !used.contains(&j_str(t, "ticket_no").to_string())).collect();
        if pool.is_empty() {
            return Err(refused("No eligible tickets remaining in the drum."));
        }
        let rb = random_bytes(8).unwrap_or_else(|_| vec![0u8; 8]);
        let rval = u64::from_le_bytes([rb[0], rb[1], rb[2], rb[3], rb[4], rb[5], rb[6], rb[7]]);
        let pick = pool[(rval as usize) % pool.len()];
        let w_no = j_str(pick, "ticket_no").to_string();
        let w_mid = j_i64(pick, "member_id");
        let w_name = j_str(pick, "member_name").to_string();
        let p_name = j_str(&prizes[pidx], "prize_name").to_string();
        prizes[pidx].insert("winner_ticket_no", Json::from(w_no.as_str()));
        prizes[pidx].insert("winner_member_id", Json::Int(w_mid));
        prizes[pidx].insert("winner_name", Json::from(w_name.as_str()));
        prizes[pidx].insert("drawn_at", Json::from(now_iso()));
        let winner_obj = prizes[pidx].clone();
        let all_done = prizes.iter().all(|p| !j_str(p, "winner_ticket_no").is_empty());
        st.raffles[ridx].insert("prizes", Json::Array(prizes));
        if all_done {
            st.raffles[ridx].insert("status", Json::from("completed"));
        }
        st.log_audit(j_str(&m, "name"), "RAFFLE_DRAW", &w_no, &format!("{} won {}", w_name, p_name));
        let out = Json::Array(vec![winner_obj, st.raffles_data(j_i64(&m, "id"))]);
        drop(st);
        self.persist();
        Ok(out)
    }

    pub fn submit_member_decision(&self, req: &Request, tid: i64, dec: &str) -> Result<Json, RpcError> {
        let Some(m) = self.require_active_member(req) else {
            return Err(refused("Sign in required."));
        };
        if !j_bool(&m, "is_employee") && !j_bool(&m, "is_director") {
            return Err(refused("Staff required."));
        }
        let mut st = self.state.lock().map_err(|_| RpcError::internal("Lock"))?;
        let mut credit_info = None;
        if let Some(tm) = st.member_by_id_mut(tid) {
            if dec == "approve" {
                let pledge = j_f64(tm, "pledged_share_capital").max(1000.0);
                tm.insert("status", Json::from("active"));
                tm.insert("share_capital", Json::Float(pledge));
                tm.insert("approved_by", Json::from(j_str(&m, "name")));
                tm.insert("approved_at", Json::from(now_iso()));
                credit_info = Some((j_str(tm, "name").to_string(), j_str(tm, "member_code").to_string(), pledge));
            } else {
                tm.insert("status", Json::from("rejected"));
            }
        }
        if let Some((tname, code, pledge)) = credit_info {
            st.treasury.cash_on_hand = round2(st.treasury.cash_on_hand + pledge);
            st.record_txn(tid, &tname, "share_capital", "deposit", pledge, pledge, "CBU-INIT", "Initial membership CBU pledge credited");
            st.log_audit(j_str(&m, "name"), "MEMBER_APPROVE", &code, &format!("Approved & activated {} (₱{:.0} CBU)", tname, pledge));
        }
        let out = st.approvals_data(j_i64(&m, "id"));
        drop(st);
        self.persist();
        Ok(out)
    }

    pub fn submit_staff_loan_decision(&self, req: &Request, lid: i64, dec: &str, note: &str) -> Result<Json, RpcError> {
        let Some(m) = self.require_active_member(req) else {
            return Err(refused("Sign in required."));
        };
        if !j_bool(&m, "is_employee") && !j_bool(&m, "is_director") {
            return Err(refused("Staff required."));
        }
        let mut st = self.state.lock().map_err(|_| RpcError::internal("Lock"))?;
        let Some(lidx) = st.loans.iter().position(|l| j_i64(l, "id") == lid) else {
            return Err(refused("Loan not found."));
        };
        let cfg_id = j_i64(&st.loans[lidx], "config_id");
        let prin = j_f64(&st.loans[lidx], "principal");
        let lno = j_str(&st.loans[lidx], "loan_number").to_string();
        let board_above = st.loan_configs.iter().find(|c| j_i64(c, "id") == cfg_id).map(|c| j_f64(c, "board_approval_above")).unwrap_or(50000.0);
        if dec == "approve" {
            let next_st = if prin > board_above { "pending_board" } else { "approved" };
            st.loans[lidx].insert("status", Json::from(next_st));
            st.loans[lidx].insert("staff_reviewed_by", Json::from(j_str(&m, "name")));
            st.log_audit(j_str(&m, "name"), "LOAN_REVIEW", &lno, &format!("Staff approved -> {}", next_st));
        } else {
            st.loans[lidx].insert("status", Json::from("rejected"));
            st.loans[lidx].insert("rejection_reason", Json::from(if note.trim().is_empty() { "Declined by credit review." } else { note.trim() }));
            st.log_audit(j_str(&m, "name"), "LOAN_REJECT", &lno, "Declined in credit review");
        }
        let out = st.approvals_data(j_i64(&m, "id"));
        drop(st);
        self.persist();
        Ok(out)
    }

    pub fn submit_board_loan_decision(&self, req: &Request, lid: i64, vote: &str, note: &str) -> Result<Json, RpcError> {
        let Some(m) = self.require_active_member(req) else {
            return Err(refused("Sign in required."));
        };
        let mut st = self.state.lock().map_err(|_| RpcError::internal("Lock"))?;
        let res = apply_board_loan_vote(&mut st, &m, lid, vote, note);
        res.map_err(refused)?;
        let out = st.approvals_data(j_i64(&m, "id"));
        drop(st);
        self.persist();
        Ok(out)
    }

    pub fn submit_disburse_loan(&self, req: &Request, lid: i64) -> Result<Json, RpcError> {
        let Some(m) = self.require_active_member(req) else {
            return Err(refused("Sign in required."));
        };
        let mut st = self.state.lock().map_err(|_| RpcError::internal("Lock"))?;
        st.disburse_loan(j_i64(&m, "id"), lid).map_err(refused)?;
        let out = st.approvals_data(j_i64(&m, "id"));
        drop(st);
        self.persist();
        Ok(out)
    }

    pub fn submit_petty_cash_action(&self, req: &Request, vid: i64, act: &str) -> Result<Json, RpcError> {
        let Some(m) = self.require_active_member(req) else {
            return Err(refused("Sign in required."));
        };
        let mut st = self.state.lock().map_err(|_| RpcError::internal("Lock"))?;
        apply_voucher_step(&mut st, &m, vid, act, 0.0, "").map_err(refused)?;
        let out = st.approvals_data(j_i64(&m, "id"));
        drop(st);
        self.persist();
        Ok(out)
    }

    pub fn employees_save_loan_config(
        &self,
        req: &Request,
        id: i64,
        code: &str,
        name: &str,
        desc: &str,
        rate: f64,
        method: &str,
        min_a: f64,
        max_a: f64,
        min_t: i64,
        max_t: i64,
        fee: f64,
        cm: i64,
        cbu_r: f64,
        board_a: f64,
        is_app: bool,
        active: bool,
    ) -> Result<Json, RpcError> {
        let Some(m) = self.require_active_member(req) else {
            return Err(refused("Sign in required."));
        };
        if !j_bool(&m, "is_employee") && !j_bool(&m, "is_director") {
            return Err(refused("Staff required."));
        }
        let code = code.trim().to_uppercase();
        let name = name.trim();
        if name.is_empty() {
            return Err(refused("Product name is required."));
        }
        let mut st = self.state.lock().map_err(|_| RpcError::internal("Lock"))?;
        if id > 0 {
            if let Some(c) = st.loan_configs.iter_mut().find(|x| j_i64(x, "id") == id) {
                *c = loan_cfg_json(id, &code, name, desc, rate, method, min_a, max_a, min_t, max_t, fee, cm, cbu_r, board_a, is_app, active);
            }
        } else {
            let nid = st.next_id("loan_config");
            st.loan_configs.push(loan_cfg_json(nid, &code, name, desc, rate, method, min_a, max_a, min_t, max_t, fee, cm, cbu_r, board_a, is_app, active));
        }
        st.log_audit(j_str(&m, "name"), "LOAN_CONFIG", &code, &format!("Saved loan config {}", name));
        let out = st.employees_data(j_i64(&m, "id"));
        drop(st);
        self.persist();
        Ok(out)
    }

    pub fn employees_save_product(
        &self,
        req: &Request,
        id: i64,
        sku: &str,
        name: &str,
        cat: &str,
        rprice: f64,
        mprice: f64,
        stock: i64,
        app_el: bool,
        war: i64,
        desc: &str,
    ) -> Result<Json, RpcError> {
        let Some(m) = self.require_active_member(req) else {
            return Err(refused("Sign in required."));
        };
        if !j_bool(&m, "is_employee") && !j_bool(&m, "is_director") {
            return Err(refused("Staff required."));
        }
        let sku = sku.trim().to_uppercase();
        let name = name.trim();
        if sku.is_empty() || name.is_empty() {
            return Err(refused("SKU and product name are required."));
        }
        let mut st = self.state.lock().map_err(|_| RpcError::internal("Lock"))?;
        if id > 0 {
            if let Some(p) = st.store_products.iter_mut().find(|x| j_i64(x, "id") == id) {
                *p = product_json(id, &sku, name, cat, rprice, mprice, stock, app_el, war, desc);
            }
        } else {
            let nid = st.next_id("product");
            st.store_products.push(product_json(nid, &sku, name, cat, rprice, mprice, stock, app_el, war, desc));
        }
        st.log_audit(j_str(&m, "name"), "STORE_PRODUCT", &sku, &format!("Saved store item {}", name));
        let out = st.employees_data(j_i64(&m, "id"));
        drop(st);
        self.persist();
        Ok(out)
    }

    pub fn employees_save_roles(&self, req: &Request, tid: i64, is_emp: bool, srole: &str, sal: f64, is_dir: bool, brole: &str) -> Result<Json, RpcError> {
        let Some(m) = self.require_active_member(req) else {
            return Err(refused("Sign in required."));
        };
        if !j_bool(&m, "is_director") && j_str(&m, "staff_role") != "manager" {
            return Err(refused("Board Director or Manager authorization required."));
        }
        let mut st = self.state.lock().map_err(|_| RpcError::internal("Lock"))?;
        let mut target_name = String::new();
        if let Some(tm) = st.member_by_id_mut(tid) {
            tm.insert("is_employee", Json::Bool(is_emp));
            tm.insert("staff_role", Json::from(if is_emp { srole } else { "none" }));
            tm.insert("monthly_salary", Json::Float(if is_emp { sal } else { 0.0 }));
            tm.insert("is_director", Json::Bool(is_dir));
            tm.insert("board_role", Json::from(if is_dir { brole } else { "none" }));
            target_name = j_str(tm, "name").to_string();
        }
        st.log_audit(j_str(&m, "name"), "ROLE_UPDATE", &target_name, &format!("Updated staff={} board={}", srole, brole));
        let out = st.employees_data(j_i64(&m, "id"));
        drop(st);
        self.persist();
        Ok(out)
    }

    pub fn submit_resolution(&self, req: &Request, title: &str, cat: &str, summary: &str) -> Result<Json, RpcError> {
        let Some(m) = self.require_active_member(req) else {
            return Err(refused("Sign in required."));
        };
        if !j_bool(&m, "is_director") {
            return Err(refused("Only Board Directors can file resolutions."));
        }
        let title = title.trim();
        let summary = summary.trim();
        if title.is_empty() || summary.is_empty() {
            return Err(refused("Title and motion summary are required."));
        }
        let mut st = self.state.lock().map_err(|_| RpcError::internal("Lock"))?;
        let id = st.next_id("resolution");
        let code = format!("RES-2026-{:02}", id);
        let res = Json::from_pairs([
            ("id", Json::Int(id)),
            ("code", Json::from(code.as_str())),
            ("title", Json::from(title)),
            ("category", Json::from(cat)),
            ("summary", Json::from(summary)),
            ("proposed_by", Json::from(j_str(&m, "name"))),
            ("status", Json::from("open")),
            ("votes", Json::Array(vec![vote_json(j_i64(&m, "id"), j_str(&m, "name"), "approve", "Proposer vote", &now_iso())])),
            ("created_at", Json::from(now_iso())),
        ]);
        st.board_resolutions.insert(0, res);
        st.log_audit(j_str(&m, "name"), "BOARD_RESOLUTION", &code, title);
        let out = st.board_data(j_i64(&m, "id"));
        drop(st);
        self.persist();
        Ok(out)
    }

    pub fn submit_resolution_vote(&self, req: &Request, rid: i64, vote: &str, remark: &str) -> Result<Json, RpcError> {
        let Some(m) = self.require_active_member(req) else {
            return Err(refused("Sign in required."));
        };
        if !j_bool(&m, "is_director") {
            return Err(refused("Only Board Directors can vote."));
        }
        let mut st = self.state.lock().map_err(|_| RpcError::internal("Lock"))?;
        let dir_count = st.members.iter().filter(|x| j_bool(x, "is_director") && j_str(x, "status") == "active").count().max(1);
        let quorum = ((dir_count + 1) / 2).max(2);
        let Some(idx) = st.board_resolutions.iter().position(|r| j_i64(r, "id") == rid) else {
            return Err(refused("Resolution not found."));
        };
        let mut votes = j_arr(&st.board_resolutions[idx], "votes");
        if votes.iter().any(|v| j_i64(v, "member_id") == j_i64(&m, "id")) {
            return Err(refused("You have already voted on this resolution."));
        }
        votes.push(vote_json(j_i64(&m, "id"), j_str(&m, "name"), vote, remark, &now_iso()));
        let approves = votes.iter().filter(|v| j_str(v, "vote") == "approve").count();
        let rejects = votes.iter().filter(|v| j_str(v, "vote") == "reject").count();
        let next_status = if approves >= quorum {
            "passed"
        } else if rejects >= quorum {
            "rejected"
        } else {
            "open"
        };
        let code = j_str(&st.board_resolutions[idx], "code").to_string();
        st.board_resolutions[idx].insert("votes", Json::Array(votes));
        st.board_resolutions[idx].insert("status", Json::from(next_status));
        st.log_audit(j_str(&m, "name"), "BOARD_VOTE", &code, &format!("Voted {} (status: {})", vote, next_status));
        let out = st.board_data(j_i64(&m, "id"));
        drop(st);
        self.persist();
        Ok(out)
    }

    pub fn submit_board_loan_vote(&self, req: &Request, lid: i64, vote: &str, note: &str) -> Result<Json, RpcError> {
        let Some(m) = self.require_active_member(req) else {
            return Err(refused("Sign in required."));
        };
        let mut st = self.state.lock().map_err(|_| RpcError::internal("Lock"))?;
        apply_board_loan_vote(&mut st, &m, lid, vote, note).map_err(refused)?;
        let out = st.board_data(j_i64(&m, "id"));
        drop(st);
        self.persist();
        Ok(out)
    }

    pub fn submit_petty_voucher(&self, req: &Request, payee: &str, cat: &str, amount: f64, purp: &str, rref: &str) -> Result<Json, RpcError> {
        let Some(m) = self.require_active_member(req) else {
            return Err(refused("Sign in required."));
        };
        if !j_bool(&m, "is_employee") && !j_bool(&m, "is_director") {
            return Err(refused("Staff required."));
        }
        let payee = payee.trim();
        let amt = round2(amount);
        let purp = purp.trim();
        let rref = rref.trim();
        if payee.is_empty() || purp.is_empty() || amt < 50.0 {
            return Err(refused("Payee, purpose, and amount (>= ₱50) are required."));
        }
        let mut st = self.state.lock().map_err(|_| RpcError::internal("Lock"))?;
        let id = st.next_id("voucher");
        let vno = format!("PCV-2026-{:03}", id + 10);
        let v = Json::from_pairs([
            ("id", Json::Int(id)),
            ("voucher_no", Json::from(vno.as_str())),
            ("requested_by_id", Json::Int(j_i64(&m, "id"))),
            ("requested_by_name", Json::from(j_str(&m, "name"))),
            ("payee", Json::from(payee)),
            ("category", Json::from(cat)),
            ("purpose", Json::from(purp)),
            ("amount", Json::Float(amt)),
            ("actual_spent", Json::Null),
            ("receipt_ref", Json::from(if rref.is_empty() { "EST-NEW" } else { rref })),
            ("status", Json::from("requested")),
            ("approved_by", Json::Null),
            ("created_at", Json::from(now_iso())),
        ]);
        let mut vouchers = j_arr(&st.petty_cash, "vouchers");
        vouchers.insert(0, v);
        st.petty_cash.insert("vouchers", Json::Array(vouchers));
        st.log_audit(j_str(&m, "name"), "PCV_REQUEST", &vno, &format!("Requested ₱{:.2} for {}", amt, payee));
        let out = st.petty_cash_data(j_i64(&m, "id"));
        drop(st);
        self.persist();
        Ok(out)
    }

    pub fn submit_voucher_step(&self, req: &Request, vid: i64, act: &str, spent: f64, rref: &str) -> Result<Json, RpcError> {
        let Some(m) = self.require_active_member(req) else {
            return Err(refused("Sign in required."));
        };
        let mut st = self.state.lock().map_err(|_| RpcError::internal("Lock"))?;
        apply_voucher_step(&mut st, &m, vid, act, spent, rref).map_err(refused)?;
        let out = st.petty_cash_data(j_i64(&m, "id"));
        drop(st);
        self.persist();
        Ok(out)
    }

    pub fn submit_replenish(&self, req: &Request, amount: f64, note: &str) -> Result<Json, RpcError> {
        let Some(m) = self.require_active_member(req) else {
            return Err(refused("Sign in required."));
        };
        if !j_bool(&m, "is_employee") && !j_bool(&m, "is_director") {
            return Err(refused("Staff required."));
        }
        let amt = round2(amount);
        let note = note.trim();
        if amt < 100.0 {
            return Err(refused("Minimum replenishment is ₱100."));
        }
        let mut st = self.state.lock().map_err(|_| RpcError::internal("Lock"))?;
        let nb = round2(j_f64(&st.petty_cash, "balance") + amt);
        st.petty_cash.insert("balance", Json::Float(nb));
        st.treasury.cash_on_hand = round2((st.treasury.cash_on_hand - amt).max(0.0));
        let id = st.next_id("replenishment");
        let mut reps = j_arr(&st.petty_cash, "replenishments");
        reps.insert(
            0,
            Json::from_pairs([
                ("id", Json::Int(id)),
                ("amount", Json::Float(amt)),
                ("by_name", Json::from(j_str(&m, "name"))),
                ("note", Json::from(if note.is_empty() { "Treasury replenishment" } else { note })),
                ("created_at", Json::from(now_iso())),
            ]),
        );
        st.petty_cash.insert("replenishments", Json::Array(reps));
        st.log_audit(j_str(&m, "name"), "PCV_REPLENISH", "PETTY-CASH", &format!("Replenished ₱{:.2}", amt));
        let out = st.petty_cash_data(j_i64(&m, "id"));
        drop(st);
        self.persist();
        Ok(out)
    }

    pub fn api_export_ledger_csv(&self, req: &Request) -> Response {
        let Some(m) = self.resolve_member(req) else {
            return Response::text(401, "Sign in first");
        };
        let mid = j_i64(&m, "id");
        let st = self.state.lock().unwrap();
        let mut csv = String::from("id,date,reference,account,type,amount,balance_after,note\n");
        for r in st.savings_txns.iter().filter(|t| j_i64(t, "member_id") == mid) {
            let note = j_str(r, "note").replace('"', "\"\"");
            csv.push_str(&format!(
                "{},{},{},{},{},{:.2},{:.2},\"{}\"\n",
                j_i64(r, "id"),
                j_str(r, "created_at"),
                j_str(r, "reference"),
                j_str(r, "account_type"),
                j_str(r, "txn_type"),
                j_f64(r, "amount"),
                j_f64(r, "balance_after"),
                note
            ));
        }
        let mut resp = Response::bytes(200, "text/csv; charset=utf-8", csv.into_bytes());
        let _ = resp.set_header("Content-Disposition", "attachment; filename=\"bayanicoop-ledger.csv\"");
        let _ = resp.set_header("Cache-Control", "no-store");
        resp
    }

    pub fn api_health(&self, _: &Request) -> Response {
        Response::json(200, &Json::from_pairs([("service", Json::from("bayanicoop-api"))]))
    }

    pub fn api_v1_health(&self, _: &Request) -> Response {
        Response::json(200, &Json::from_pairs([("service", Json::from("bayanicoop-api"))]))
    }

    pub fn api_v1_summary(&self, _: &Request) -> Response {
        let st = self.state.lock().unwrap();
        Response::json(200, &st.balance_sheet())
    }

    pub fn api_v1_loan_configs(&self, _: &Request) -> Response {
        let st = self.state.lock().unwrap();
        Response::json(200, &Json::Array(st.loan_configs.clone()))
    }

    pub fn api_v1_loan_quote(&self, req: &Request) -> Response {
        let cid: i64 = req.query.get("config_id").and_then(|s| s.parse().ok()).unwrap_or(1);
        let prin: f64 = req.query.get("principal").and_then(|s| s.parse().ok()).unwrap_or(20000.0);
        let term: i64 = req.query.get("term_months").and_then(|s| s.parse().ok()).unwrap_or(12);
        let st = self.state.lock().unwrap();
        match st.preview_quote(cid, prin, term, 0.0) {
            Some(q) => Response::json(200, &q),
            None => Response::json(404, &Json::from_pairs([("error", Json::from("Loan config not found"))])),
        }
    }

    pub fn api_v1_store_products(&self, _: &Request) -> Response {
        let st = self.state.lock().unwrap();
        Response::json(200, &Json::Array(st.store_products.clone()))
    }

    pub fn api_v1_raffles(&self, _: &Request) -> Response {
        let st = self.state.lock().unwrap();
        Response::json(200, &Json::Array(st.raffles.clone()))
    }

    pub fn coop_treasury(&self) -> Result<Json, String> {
        let st = self.state.lock().unwrap();
        let bs = st.balance_sheet();
        Ok(Json::Array(vec![
            Json::from_pairs([("label", Json::from("Total Assets (₱)")), ("value", bs.get("total_assets").cloned().unwrap_or(Json::Int(0)))]),
            Json::from_pairs([("label", Json::from("Loans Receivable (₱)")), ("value", bs.get("loans_receivable").cloned().unwrap_or(Json::Int(0)))]),
            Json::from_pairs([("label", Json::from("Active Members")), ("value", bs.get("active_member_count").cloned().unwrap_or(Json::Int(0)))]),
            Json::from_pairs([("label", Json::from("Net Surplus (₱)")), ("value", bs.get("net_surplus").cloned().unwrap_or(Json::Int(0)))]),
        ]))
    }

    pub fn coop_members(&self) -> Result<Json, String> {
        let st = self.state.lock().unwrap();
        Ok(Json::Array(st.members.clone()))
    }
}

fn apply_board_loan_vote(st: &mut Coop, m: &Json, loan_id: i64, vote: &str, note: &str) -> Result<(), String> {
    if !j_bool(m, "is_director") {
        return Err("Only Board Directors can cast board loan votes.".into());
    }
    let dir_count = st.members.iter().filter(|x| j_bool(x, "is_director") && j_str(x, "status") == "active").count().max(1);
    let quorum = ((dir_count + 1) / 2).max(2);
    let lidx = st.loans.iter().position(|l| j_i64(l, "id") == loan_id).ok_or("Loan not found.")?;
    if j_str(&st.loans[lidx], "status") != "pending_board" {
        return Err("Loan is not awaiting Board vote.".into());
    }
    let mut votes = j_arr(&st.loans[lidx], "board_votes");
    if votes.iter().any(|v| j_i64(v, "member_id") == j_i64(m, "id")) {
        return Err("You already voted on this loan.".into());
    }
    votes.push(Json::from_pairs([
        ("member_id", Json::Int(j_i64(m, "id"))),
        ("member_name", Json::from(j_str(m, "name"))),
        ("vote", Json::from(vote)),
        ("note", Json::from(note)),
        ("voted_at", Json::from(now_iso())),
    ]));
    let app = votes.iter().filter(|v| j_str(v, "vote") == "approve").count();
    let rej = votes.iter().filter(|v| j_str(v, "vote") == "reject").count();
    let lno = j_str(&st.loans[lidx], "loan_number").to_string();
    st.loans[lidx].insert("board_votes", Json::Array(votes));
    if app >= quorum {
        st.loans[lidx].insert("status", Json::from("approved"));
    } else if rej >= quorum {
        st.loans[lidx].insert("status", Json::from("rejected"));
        st.loans[lidx].insert("rejection_reason", Json::from("Rejected by Board of Directors quorum."));
    }
    st.log_audit(j_str(m, "name"), "BOARD_LOAN_VOTE", &lno, &format!("Board voted {}", vote));
    Ok(())
}

fn apply_voucher_step(st: &mut Coop, m: &Json, vid: i64, action: &str, actual_spent: f64, receipt_ref: &str) -> Result<(), String> {
    if !j_bool(m, "is_employee") && !j_bool(m, "is_director") {
        return Err("Staff or Director authorization required.".into());
    }
    let mut vouchers = j_arr(&st.petty_cash, "vouchers");
    let idx = vouchers.iter().position(|v| j_i64(v, "id") == vid).ok_or("Voucher not found.")?;
    let amt = j_f64(&vouchers[idx], "amount");
    let vno = j_str(&vouchers[idx], "voucher_no").to_string();
    let mut pc_bal = j_f64(&st.petty_cash, "balance");
    match action {
        "approve" => {
            vouchers[idx].insert("status", Json::from("approved"));
            vouchers[idx].insert("approved_by", Json::from(j_str(m, "name")));
        }
        "reject" => {
            vouchers[idx].insert("status", Json::from("rejected"));
        }
        "disburse" => {
            if pc_bal < amt {
                return Err("Insufficient petty cash balance for disbursement.".into());
            }
            pc_bal = round2(pc_bal - amt);
            vouchers[idx].insert("status", Json::from("disbursed"));
        }
        "liquidate" => {
            let spent = if actual_spent > 0.0 { round2(actual_spent) } else { amt };
            let refund = round2(amt - spent);
            pc_bal = round2((pc_bal + refund).max(0.0));
            vouchers[idx].insert("actual_spent", Json::Float(spent));
            if !receipt_ref.trim().is_empty() {
                vouchers[idx].insert("receipt_ref", Json::from(receipt_ref.trim()));
            }
            vouchers[idx].insert("status", Json::from("liquidated"));
        }
        _ => return Err("Unknown petty cash action.".into()),
    }
    st.petty_cash.insert("balance", Json::Float(pc_bal));
    st.petty_cash.insert("vouchers", Json::Array(vouchers));
    st.log_audit(j_str(m, "name"), "PETTY_CASH", &vno, &format!("Voucher action: {}", action));
    Ok(())
}

fn compute_quote(config: &Json, principal: f64, term_months: i64, down_payment: f64) -> Json {
    let financed = round2(principal.max(0.0));
    let months = term_months.max(1);
    let annual_pct = j_f64(config, "interest_rate_annual");
    let annual_rate = annual_pct / 100.0;
    let fee_pct = j_f64(config, "processing_fee_pct");
    let processing_fee = round2(financed * (fee_pct / 100.0));
    let net_proceeds = round2(financed - processing_fee);
    let method = j_str(config, "interest_method");
    let (monthly_payment, total_interest) = if method == "flat" {
        let ti = round2(financed * annual_rate * (months as f64 / 12.0));
        let mp = round2((financed + ti) / months as f64);
        (mp, ti)
    } else {
        let r = annual_rate / 12.0;
        if r <= 0.0 {
            (round2(financed / months as f64), 0.0)
        } else {
            let factor = (1.0 + r).powi(months as i32);
            let mp = round2((financed * r * factor) / (factor - 1.0));
            let ti = round2(mp * months as f64 - financed);
            (mp, ti)
        }
    };
    let total_payable = round2(financed + total_interest);
    Json::from_pairs([
        ("principal", Json::Float(financed)),
        ("down_payment", Json::Float(round2(down_payment.max(0.0)))),
        ("term_months", Json::Int(months)),
        ("interest_rate_annual", Json::Float(annual_pct)),
        ("interest_method", Json::from(method)),
        ("processing_fee", Json::Float(processing_fee)),
        ("net_proceeds", Json::Float(net_proceeds)),
        ("monthly_payment", Json::Float(monthly_payment)),
        ("total_interest", Json::Float(total_interest)),
        ("total_payable", Json::Float(total_payable)),
    ])
}

fn build_schedule(quote: &Json, start_ymd: &str) -> Vec<Json> {
    let months = j_i64(quote, "term_months").max(1);
    let mut remaining = j_f64(quote, "principal");
    let annual_rate = j_f64(quote, "interest_rate_annual") / 100.0;
    let r = annual_rate / 12.0;
    let method = j_str(quote, "interest_method");
    let total_int = j_f64(quote, "total_interest");
    let mp = j_f64(quote, "monthly_payment");

    let parts: Vec<i32> = start_ymd.split('-').filter_map(|p| p.parse().ok()).collect();
    let (sy, sm, sd) = if parts.len() == 3 { (parts[0], parts[1], parts[2]) } else { (2026, 12, 1) };

    let mut rows = Vec::with_capacity(months as usize);
    for i in 1..=months {
        let total_m = (sm - 1) + i as i32;
        let y = sy + total_m.div_euclid(12);
        let m = total_m.rem_euclid(12) + 1;
        let d = sd.min(28);
        let due = format!("{:04}-{:02}-{:02}", y, m, d);
        let (prin_part, int_part) = if method == "flat" {
            let ip = round2(total_int / months as f64);
            let pp = if i == months { round2(remaining) } else { round2(j_f64(quote, "principal") / months as f64) };
            (pp, ip)
        } else {
            let ip = round2(remaining * r);
            let pp = if i == months { round2(remaining) } else { round2((mp - ip).max(0.0)) };
            (pp, ip)
        };
        remaining = round2((remaining - prin_part).max(0.0));
        rows.push(Json::from_pairs([
            ("installment", Json::Int(i)),
            ("due_date", Json::from(due)),
            ("principal", Json::Float(prin_part)),
            ("interest", Json::Float(int_part)),
            ("total", Json::Float(round2(prin_part + int_part))),
            ("paid", Json::Bool(false)),
            ("paid_at", Json::Null),
        ]));
    }
    rows
}

fn now_iso() -> String {
    format_ts_iso(now_ts())
}

fn acct_field(a: &str) -> &'static str {
    match a {
        "share_capital" => "share_capital",
        "time_deposit" => "time_deposit",
        _ => "regular_savings",
    }
}

/// What the member may read of what went wrong.
fn refused(message: impl Into<String>) -> RpcError {
    RpcError::new(422, message)
}

fn round2(v: f64) -> f64 {
    (v * 100.0).round() / 100.0
}

fn j_i64(j: &Json, k: &str) -> i64 {
    j.get(k).and_then(Json::as_i64).unwrap_or(0)
}
fn j_f64(j: &Json, k: &str) -> f64 {
    j.get(k).and_then(Json::as_f64).unwrap_or(0.0)
}
fn j_bool(j: &Json, k: &str) -> bool {
    j.get(k).and_then(Json::as_bool).unwrap_or(false)
}
fn j_str<'a>(j: &'a Json, k: &str) -> &'a str {
    j.get(k).and_then(Json::as_str).unwrap_or("")
}
fn j_arr(j: &Json, k: &str) -> Vec<Json> {
    j.get(k).and_then(Json::as_array).map(|a| a.to_vec()).unwrap_or_default()
}

#[allow(clippy::too_many_arguments)]
fn member_json(
    id: i64,
    code: &str,
    name: &str,
    email: &str,
    phone: &str,
    dept: &str,
    addr: &str,
    status: &str,
    is_emp: bool,
    srole: &str,
    sal: f64,
    is_dir: bool,
    brole: &str,
    cbu: f64,
    sav: f64,
    td: f64,
    pts: i64,
    pledge: f64,
    created: &str,
) -> Json {
    let role_label = if is_dir && is_emp {
        format!("Board {} & {}", title_case(brole), title_case(srole))
    } else if is_dir {
        format!("Board {}", title_case(brole))
    } else if is_emp {
        format!("Employee · {}", title_case(srole))
    } else if status == "active" {
        "Active Member".to_string()
    } else {
        "Pending Approval".to_string()
    };
    Json::from_pairs([
        ("id", Json::Int(id)),
        ("member_code", Json::from(code)),
        ("name", Json::from(name)),
        ("email", Json::from(email)),
        ("phone", Json::from(phone)),
        ("department", Json::from(dept)),
        ("address", Json::from(addr)),
        ("status", Json::from(status)),
        ("is_employee", Json::Bool(is_emp)),
        ("staff_role", Json::from(srole)),
        ("monthly_salary", Json::Float(sal)),
        ("is_director", Json::Bool(is_dir)),
        ("board_role", Json::from(brole)),
        ("role_label", Json::from(role_label)),
        ("share_capital", Json::Float(cbu)),
        ("regular_savings", Json::Float(sav)),
        ("time_deposit", Json::Float(td)),
        ("reward_points", Json::Int(pts)),
        ("pledged_share_capital", Json::Float(pledge)),
        ("created_at", Json::from(created)),
    ])
}

#[allow(clippy::too_many_arguments)]
fn loan_cfg_json(
    id: i64,
    code: &str,
    name: &str,
    desc: &str,
    rate: f64,
    method: &str,
    min_a: f64,
    max_a: f64,
    min_t: i64,
    max_t: i64,
    fee: f64,
    cm: i64,
    cbu_r: f64,
    board_a: f64,
    is_app: bool,
    active: bool,
) -> Json {
    Json::from_pairs([
        ("id", Json::Int(id)),
        ("code", Json::from(code)),
        ("name", Json::from(name)),
        ("description", Json::from(desc)),
        ("interest_rate_annual", Json::Float(rate)),
        ("interest_method", Json::from(method)),
        ("min_amount", Json::Float(min_a)),
        ("max_amount", Json::Float(max_a)),
        ("min_term_months", Json::Int(min_t)),
        ("max_term_months", Json::Int(max_t)),
        ("processing_fee_pct", Json::Float(fee)),
        ("required_co_makers", Json::Int(cm)),
        ("min_share_capital_ratio", Json::Float(cbu_r)),
        ("board_approval_above", Json::Float(board_a)),
        ("is_appliance", Json::Bool(is_app)),
        ("active", Json::Bool(active)),
    ])
}

#[allow(clippy::too_many_arguments)]
fn product_json(id: i64, sku: &str, name: &str, cat: &str, rprice: f64, mprice: f64, stock: i64, app_el: bool, war: i64, desc: &str) -> Json {
    Json::from_pairs([
        ("id", Json::Int(id)),
        ("sku", Json::from(sku)),
        ("name", Json::from(name)),
        ("category", Json::from(cat)),
        ("retail_price", Json::Float(rprice)),
        ("member_price", Json::Float(mprice)),
        ("stock", Json::Int(stock)),
        ("appliance_eligible", Json::Bool(app_el)),
        ("warranty_months", Json::Int(war)),
        ("description", Json::from(desc)),
    ])
}

#[allow(clippy::too_many_arguments)]
fn cm_json(id: i64, loan_id: i64, loan_no: &str, b_id: i64, b_name: &str, cm_id: i64, cm_name: &str, amt: f64, status: &str, note: Option<&str>) -> Json {
    Json::from_pairs([
        ("id", Json::Int(id)),
        ("loan_id", Json::Int(loan_id)),
        ("loan_number", Json::from(loan_no)),
        ("borrower_id", Json::Int(b_id)),
        ("borrower_name", Json::from(b_name)),
        ("co_maker_id", Json::Int(cm_id)),
        ("co_maker_name", Json::from(cm_name)),
        ("guaranteed_amount", Json::Float(amt)),
        ("status", Json::from(status)),
        ("note", note.map(Json::from).unwrap_or(Json::Null)),
    ])
}

fn vote_json(mid: i64, name: &str, vote: &str, remark: &str, at: &str) -> Json {
    Json::from_pairs([
        ("member_id", Json::Int(mid)),
        ("member_name", Json::from(name)),
        ("vote", Json::from(vote)),
        ("remark", Json::from(remark)),
        ("voted_at", Json::from(at)),
    ])
}

fn prize_json(tier: &str, name: &str, w_no: Option<&str>, w_mid: Option<i64>, w_name: Option<&str>) -> Json {
    Json::from_pairs([
        ("tier", Json::from(tier)),
        ("prize_name", Json::from(name)),
        ("winner_ticket_no", w_no.map(Json::from).unwrap_or(Json::Null)),
        ("winner_member_id", w_mid.map(Json::Int).unwrap_or(Json::Null)),
        ("winner_name", w_name.map(Json::from).unwrap_or(Json::Null)),
    ])
}

fn ticket_json(id: i64, no: &str, mid: i64, mname: &str, reason: &str, at: &str) -> Json {
    Json::from_pairs([
        ("id", Json::Int(id)),
        ("ticket_no", Json::from(no)),
        ("member_id", Json::Int(mid)),
        ("member_name", Json::from(mname)),
        ("reason", Json::from(reason)),
        ("issued_at", Json::from(at)),
    ])
}

#[allow(clippy::too_many_arguments)]
fn txn_json(id: i64, mid: i64, mname: &str, acct: &str, tt: &str, amt: f64, bal: f64, rref: &str, note: &str, at: &str) -> Json {
    Json::from_pairs([
        ("id", Json::Int(id)),
        ("member_id", Json::Int(mid)),
        ("member_name", Json::from(mname)),
        ("account_type", Json::from(acct)),
        ("txn_type", Json::from(tt)),
        ("amount", Json::Float(amt)),
        ("balance_after", Json::Float(bal)),
        ("reference", Json::from(rref)),
        ("note", Json::from(note)),
        ("created_at", Json::from(at)),
    ])
}

fn audit_json(id: i64, actor: &str, action: &str, target: &str, detail: &str, at: &str) -> Json {
    Json::from_pairs([
        ("id", Json::Int(id)),
        ("actor_name", Json::from(actor)),
        ("action", Json::from(action)),
        ("target", Json::from(target)),
        ("detail", Json::from(detail)),
        ("created_at", Json::from(at)),
    ])
}

fn title_case(s: &str) -> String {
    s.split('_')
        .filter(|p| !p.is_empty())
        .map(|p| {
            let mut chs = p.chars();
            match chs.next() {
                Some(c) => format!("{}{}", c.to_uppercase(), chs.as_str()),
                None => String::new(),
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}
