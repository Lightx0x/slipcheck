mod tx;

fn main() {
    let path = std::env::args().nth(1).expect("usage: slipcheck <fixture.json>");
    let tx = tx::parse(&std::fs::read_to_string(path).unwrap()).unwrap();
    match tx.swap() {
        Ok(s) => println!("gave {} {}\ngot  {} {}\nfee  {} lamports\nrent {} lamports", s.gave.ui(), s.gave.mint, s.got.ui(), s.got.mint, s.fee_lamports, s.rent_lamports),
        Err(e) => println!("{e}"),
    }
}
