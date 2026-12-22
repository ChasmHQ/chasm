// SPDX-License-Identifier: MIT
pragma solidity 0.8.28;

contract SimpleVault {
    error BelowMinimum(uint256 sent, uint256 minimum);
    event Deposited(address indexed from, uint256 amount);
    event Withdrawn(address indexed to, uint256 amount);

    string public name;
    address public owner;
    uint256 public minDeposit;
    uint256 public total;
    mapping(address => uint256) public balanceOf;

    constructor(string memory _name, uint256 _minDeposit) {
        name = _name;
        minDeposit = _minDeposit;
        owner = msg.sender;
    }

    function deposit() external payable {
        if (msg.value < minDeposit) revert BelowMinimum(msg.value, minDeposit);
        balanceOf[msg.sender] += msg.value;
        total += msg.value;
        emit Deposited(msg.sender, msg.value);
    }

    function withdraw(uint256 amount) external {
        require(balanceOf[msg.sender] >= amount, "Insufficient balance");
        balanceOf[msg.sender] -= amount;
        total -= amount;
        (bool ok, ) = msg.sender.call{value: amount}("");
        require(ok, "Transfer failed");
        emit Withdrawn(msg.sender, amount);
    }

    function setMinDeposit(uint256 value) external {
        require(msg.sender == owner, "Not owner");
        minDeposit = value;
    }
}
