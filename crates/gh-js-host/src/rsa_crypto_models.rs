//! 受限 RSA 模幂运算所使用的无符号大整数模型定义。

/// 轻量级无符号大整数（32 位小端 limb 表示），专供受限 RSA 公钥模幂计算。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BigUint {
    /// 小端顺序 32 位 limb 数组。
    pub limbs: Vec<u32>,
}
