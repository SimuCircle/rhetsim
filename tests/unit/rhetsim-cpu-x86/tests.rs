use rhetsim_cpu_x86::*;

#[test]
fn kvm_model_is_not_deterministic() {
    let class = x86_class().expect("x86 class");
    let model = class
        .model_for(rhetsim_kit::backend::timing::FidelityLevel::Functional)
        .expect("x86 model");
    assert!(!model.guarantees.deterministic);
    assert!(model.guarantees.io_contract);
}
